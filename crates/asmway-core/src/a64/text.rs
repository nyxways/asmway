//! One instruction as text.

use std::collections::BTreeMap;

use yaxpeax_arch::{Decoder, U8Reader};
use yaxpeax_arm::armv8::a64::{InstDecoder, Instruction, Opcode, Operand};

use crate::model::{Function, Image, Insn, Reg};
use crate::names::display;
use crate::values::Holder;

/// How many instructions back the `adrp` of a low part is looked for. A hoisted one lies before the whole loop.
const PAGE_REACH: usize = 256;
/// How many additions after an `adrp` are followed.
const MOST_ADDITIONS: u32 = 4;

/// See `isa::text`.
pub fn text(image: &Image, function: &Function, insn: &Insn, labels: &BTreeMap<u64, String>) -> String {
    let Some(instruction) = decoded(image, insn.address) else {
        return raw(image.read(insn.address, usize::from(insn.len)).unwrap_or_default());
    };
    if let Some(line) = with_thread_offset(image, insn.address, &instruction) {
        return line;
    }
    if let Some(line) = with_low_part(image, function, labels, insn.address, &instruction) {
        return line;
    }
    let mut line = decimal(&instruction.to_string());
    for operand in instruction.operands {
        let Operand::PCOffset(offset) = operand else { continue };
        let name = |address: u64| name_of(image, function, labels, address);
        let target = insn.address.wrapping_add_signed(offset);
        let shown = match instruction.opcode {
            // The page is where the data lies in this build, and no one symbol's.
            Opcode::ADRP => "[data]".to_owned(),
            Opcode::ADR => {
                name(target).unwrap_or_else(|| format!("[{}]", segment_kind(image, target).unwrap_or("data")))
            }
            Opcode::LDR | Opcode::LDRSW | Opcode::PRFM => {
                let inner = name(target).unwrap_or_else(|| segment_kind(image, target).unwrap_or("data").to_owned());
                format!("[{inner}]")
            }
            _ => name(target).unwrap_or_else(|| "[code]".to_owned()),
        };
        line = line.replacen(&operand.to_string(), &shown, 1);
    }
    line
}

/// The instruction at the address. `None`: the bytes are no instruction, or there are too few.
pub(super) fn decoded(image: &Image, address: u64) -> Option<Instruction> {
    let bytes = image.read(address, 4)?;
    InstDecoder::default().decode(&mut U8Reader::new(bytes)).ok()
}

fn raw(bytes: &[u8]) -> String {
    if let Ok(word) = <[u8; 4]>::try_from(bytes) {
        return format!(".word 0x{:08x}", u32::from_le_bytes(word));
    }
    let bytes: Vec<String> = bytes.iter().map(|byte| format!("0x{byte:02x}")).collect();
    format!(".byte {}", bytes.join(", "))
}

/// Writes the immediates below 10 in decimal, as the other instruction sets do.
pub(super) fn decimal(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while let Some((before, after)) = rest.split_once("0x") {
        out.push_str(before);
        let len = after.bytes().take_while(u8::is_ascii_hexdigit).count();
        let (number, tail) = after.split_at_checked(len).unwrap_or((after, ""));
        let immediate = before.ends_with('#') || before.ends_with("#-");
        if !(immediate && number.len() == 1 && number.bytes().all(|digit| digit.is_ascii_digit())) {
            out.push_str("0x");
        }
        out.push_str(number);
        rest = tail;
    }
    out.push_str(rest);
    out
}

/// An `add`, a load or a store whose immediate is a part of the offset of a thread local from the thread pointer.
fn with_thread_offset(image: &Image, address: u64, instruction: &Instruction) -> Option<String> {
    let (name, addend) = image.thread_offsets.get(&address)?;
    let mut shown = display(name);
    if *addend != 0 {
        shown = format!("{shown}{addend:+}");
    }
    let [first, second, third, _] = instruction.operands;
    if instruction.opcode == Opcode::ADD {
        return match third {
            Operand::Immediate(_) => Some(format!("add {first}, {second}, {shown}")),
            Operand::ImmShift(_, shift) => Some(format!("add {first}, {second}, {shown}, lsl #{shift}")),
            _ => None,
        };
    }
    instruction.operands.into_iter().find_map(|operand| {
        let Operand::RegPreIndex(base @ 0..=30, _, false) = operand else { return None };
        let line = decimal(&instruction.to_string());
        Some(line.replacen(&decimal(&operand.to_string()), &format!("[x{base}, {shown}]"), 1))
    })
}

/// An `add`, a load or a store whose base register holds the page of an `adrp`: its offset is the low part of an address,
/// which is another number in another build.
fn with_low_part(
    image: &Image,
    function: &Function,
    labels: &BTreeMap<u64, String>,
    address: u64,
    instruction: &Instruction,
) -> Option<String> {
    let target = |register: u16, offset: u64| {
        let page = page_in(image, function, address, register)?;
        Some(page.wrapping_add(offset))
    };
    let inner = |target: u64| name_of(image, function, labels, target);
    let [first, second, third, _] = instruction.operands;
    if instruction.opcode == Opcode::ADD
        && let (Operand::RegisterOrSP(_, base), Operand::Immediate(offset)) = (second, third)
    {
        let target = target(base, u64::from(offset))?;
        let shown = inner(target).unwrap_or_else(|| format!("[{}]", segment_kind(image, target).unwrap_or("data")));
        return Some(format!("add {first}, {second}, {shown}"));
    }
    instruction.operands.into_iter().find_map(|operand| {
        let Operand::RegPreIndex(base, offset, false) = operand else { return None };
        let target = target(base, u64::try_from(offset).ok()?)?;
        let shown = inner(target).unwrap_or_else(|| segment_kind(image, target).unwrap_or("data").to_owned());
        let line = decimal(&instruction.to_string());
        Some(line.replacen(&decimal(&operand.to_string()), &format!("[x{base}, {shown}]"), 1))
    })
}

/// The address that the instruction makes, loads from or stores to, where it is the same in every run.
pub(crate) fn address_of(image: &Image, function: &Function, address: u64) -> Option<u64> {
    if image.thread_offsets.contains_key(&address) {
        return None;
    }
    let instruction = decoded(image, address)?;
    let [_, second, third, _] = instruction.operands;
    let on_page = |base: u16, offset: u64| Some(known_in(image, function, address, base, 0)?.wrapping_add(offset));
    match instruction.opcode {
        // Half of an address.
        Opcode::ADRP => None,
        Opcode::ADD => match (second, third) {
            (Operand::RegisterOrSP(_, base), Operand::Immediate(offset)) => on_page(base, offset.into()),
            _ => None,
        },
        Opcode::ADR | Opcode::LDR | Opcode::LDRSW if matches!(second, Operand::PCOffset(_)) => {
            let Operand::PCOffset(offset) = second else { return None };
            Some(address.wrapping_add_signed(offset))
        }
        _ => instruction.operands.into_iter().find_map(|operand| {
            let Operand::RegPreIndex(base, offset, false) = operand else { return None };
            on_page(base, u64::try_from(offset).ok()?)
        }),
    }
}

/// The page that an `adrp` before the instruction put into the register, when nothing wrote the register since. It is
/// looked for past the start of the block, because compilers move an `adrp` out of a loop and leave the low part in it.
fn page_in(image: &Image, function: &Function, address: u64, register: u16) -> Option<u64> {
    // As a base, 31 is the stack pointer.
    if register == 31 {
        return None;
    }
    let wanted = u8::try_from(register).ok().and_then(|number| super::facts::register(number, false))?;
    let mut at = address;
    for _ in 0..PAGE_REACH {
        at = at.checked_sub(4).filter(|&at| at >= function.address)?;
        let before = decoded(image, at)?;
        if before.opcode == Opcode::ADRP
            && let [Operand::Register(_, written), Operand::PCOffset(offset), ..] = before.operands
            && written == register
        {
            return Some((at & !0xfff).wrapping_add_signed(offset));
        }
        // A call writes what a callee may overwrite, which leaves x19 to x28.
        if does_not_go_on(before.opcode) || super::facts::facts(&before, at).writes.has(wanted) {
            return None;
        }
    }
    None
}

/// The address in the register, from an `adrp` and the additions after it: compilers also reach one variable from the address
/// of another.
fn known_in(image: &Image, function: &Function, address: u64, register: u16, depth: u32) -> Option<u64> {
    if let Some(page) = page_in(image, function, address, register) {
        return Some(page);
    }
    if register == 31 || depth == MOST_ADDITIONS {
        return None;
    }
    let wanted = u8::try_from(register).ok().and_then(|number| super::facts::register(number, false))?;
    let mut at = address;
    for _ in 0..PAGE_REACH {
        at = at.checked_sub(4).filter(|&at| at >= function.address)?;
        let before = decoded(image, at)?;
        if does_not_go_on(before.opcode) {
            return None;
        }
        if super::facts::facts(&before, at).writes.has(wanted) {
            let [_, Operand::RegisterOrSP(_, base), Operand::Immediate(offset), _] = before.operands else {
                return None;
            };
            let is_add = before.opcode == Opcode::ADD;
            return is_add.then(|| known_in(image, function, at, base, depth + 1))??.checked_add(offset.into());
        }
    }
    None
}

/// What comes after these is reached from elsewhere, with other contents in the registers.
fn does_not_go_on(opcode: Opcode) -> bool {
    matches!(
        opcode,
        Opcode::B
            | Opcode::BR
            | Opcode::BRAA
            | Opcode::BRAAZ
            | Opcode::BRAB
            | Opcode::BRABZ
            | Opcode::RET
            | Opcode::RETAA
            | Opcode::RETAB
            | Opcode::ERET
            | Opcode::ERETAA
            | Opcode::ERETAB
            | Opcode::BRK
            | Opcode::UDF
    )
}

fn name_of(image: &Image, function: &Function, labels: &BTreeMap<u64, String>, address: u64) -> Option<String> {
    if let Some(label) = labels.get(&address) {
        return Some(label.clone());
    }
    // A symbol in the middle of the function is a label of this build only.
    let offset = address.wrapping_sub(function.address);
    if offset > 0 && offset < function.size {
        return None;
    }
    image.name_at(address).map(display)
}

/// `code` or `data`, after the segment that the address is in.
fn segment_kind(image: &Image, address: u64) -> Option<&'static str> {
    let segment = image.segments.iter().find(|segment| {
        address.checked_sub(segment.address).is_some_and(|offset| offset < segment.bytes.len() as u64)
    })?;
    Some(if segment.executable { "code" } else { "data" })
}

/// See `isa::register`.
pub fn register(holder: Holder, packed: u8) -> String {
    // A vector register is named `v` at every width: the arrangement in the instruction says the rest.
    let _ = packed;
    match holder {
        Holder::General(Reg::SP) => "sp".to_owned(),
        Holder::General(reg) => format!("x{}", super::facts::number(reg)),
        Holder::Vector(number) => format!("v{number}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Class, Facts, Flow, Segment};

    /// The last of `words`, which start at 0x1000, with 32 bytes of data at 0x2000.
    fn line(words: &[u32], names: &[(u64, &str)], labels: &[(u64, &str)]) -> String {
        let code: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
        let segment =
            |address, bytes: &[u8], executable| Segment { address, bytes: bytes.to_vec(), executable, writable: false };
        let size = code.len() as u64;
        let image = Image {
            segments: vec![segment(0x1000, &code, true), segment(0x2000, &[0; 32], false)],
            names: names.iter().map(|&(address, name)| (address, name.to_owned())).collect(),
            ..Image::default()
        };
        let function = Function { address: 0x1000, size, name: None };
        let labels = labels.iter().map(|&(address, label)| (address, label.to_owned())).collect();
        let insn = Insn { address: 0x1000 + size - 4, len: 4, flow: Flow::Next, facts: Facts::nothing(Class::Other) };
        text(&image, &function, &insn, &labels)
    }

    #[test]
    fn operands_and_numbers() {
        assert_eq!(line(&[0xB869_79F0], &[], &[]), "ldr w16, [x15, x9, lsl #2]");
        assert_eq!(line(&[0x9100_0529], &[], &[]), "add x9, x9, #1");
        assert_eq!(line(&[0xF100_60DF], &[], &[]), "cmp x6, #0x18");
        assert_eq!(line(&[0xA9BF_4FF4], &[], &[]), "stp x20, x19, [sp, #-0x10]!");
        assert_eq!(line(&[0xD65F_03C0], &[], &[]), "ret");
    }

    #[test]
    fn targets_are_names() {
        // bl to 0x2000
        assert_eq!(line(&[0x9400_0400], &[(0x2000, "memcpy")], &[]), "bl memcpy");
        assert_eq!(line(&[0x9400_0400], &[], &[]), "bl [code]");
        // b.ne to itself
        assert_eq!(line(&[0x5400_0001], &[], &[(0x1000, "b3")]), "b.ne b3");
        assert_eq!(line(&[0x5400_0001], &[], &[]), "b.ne [code]");
    }

    #[test]
    fn a_page_and_its_low_part() {
        // adrp x8, 0x2000
        let adrp = 0xB000_0008;
        assert_eq!(line(&[adrp], &[(0x2000, "table")], &[]), "adrp x8, [data]");
        // add x8, x8, #0x10
        assert_eq!(line(&[adrp, 0x9100_4108], &[], &[]), "add x8, x8, [data]");
        assert_eq!(line(&[adrp, 0x9100_4108], &[(0x2010, "table")], &[]), "add x8, x8, table");
        // ldr x9, [x8, #8] and ldr x9, [x8]
        assert_eq!(line(&[adrp, 0xF940_0509], &[(0x2008, "table")], &[]), "ldr x9, [x8, table]");
        assert_eq!(line(&[adrp, 0xF940_0109], &[], &[]), "ldr x9, [x8, data]");
    }

    #[test]
    fn an_offset_from_no_page_stays() {
        let adrp = 0xB000_0008;
        assert_eq!(line(&[0xF940_0509], &[], &[]), "ldr x9, [x8, #8]");
        // x8 is written in between.
        assert_eq!(line(&[adrp, 0x9100_4108, 0xF940_0509], &[], &[]), "ldr x9, [x8, #8]");
        // After a `ret` or a `b` the code is reached from elsewhere.
        assert_eq!(line(&[adrp, 0xD65F_03C0, 0xF940_0509], &[], &[]), "ldr x9, [x8, #8]");
        assert_eq!(line(&[adrp, 0x1400_0001, 0xF940_0509], &[], &[]), "ldr x9, [x8, #8]");
        // A callee may overwrite x8.
        assert_eq!(line(&[adrp, 0x9400_0400, 0xF940_0509], &[], &[]), "ldr x9, [x8, #8]");
    }

    #[test]
    fn addresses_from_a_page_and_additions() {
        let of = |words: &[u32]| {
            let bytes: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
            let size = bytes.len() as u64;
            let segments = vec![Segment { address: 0x1000, bytes, executable: true, writable: false }];
            let function = Function { address: 0x1000, size, name: None };
            address_of(&Image { segments, ..Image::default() }, &function, 0x1000 + size - 4)
        };
        // adrp x8, 0x2000; add x8, x8, #0x10; ldr x9, [x8, #8]
        let (adrp, add, ldr) = (0xB000_0008, 0x9100_4108, 0xF940_0509);
        assert_eq!(of(&[adrp]), None);
        assert_eq!(of(&[adrp, ldr]), Some(0x2008));
        assert_eq!(of(&[adrp, add]), Some(0x2010));
        assert_eq!(of(&[adrp, add, ldr]), Some(0x2018));
        assert_eq!(of(&[adrp, add, add]), Some(0x2020));
        // mov x8, x9 in between.
        assert_eq!(of(&[adrp, 0xAA09_03E8, ldr]), None);
        assert_eq!(of(&[add, ldr]), None);
        // ldr x0, 0x1008
        assert_eq!(of(&[0x5800_0040]), Some(0x1008));
    }

    #[test]
    fn a_page_hoisted_out_of_a_loop() {
        // adrp x8, 0x2000; loop: add x9, x9, #1; ldr x9, [x8, #8]
        let words = [0xB000_0008, 0x9100_0529, 0xF940_0509];
        assert_eq!(line(&words, &[(0x2008, "table")], &[(0x1004, "b1")]), "ldr x9, [x8, table]");
        // adrp x20, 0x2000; bl; ldr x9, [x20, #8]: a callee keeps x20.
        assert_eq!(line(&[0xB000_0014, 0x9400_0400, 0xF940_0689], &[], &[]), "ldr x9, [x20, data]");
        // str x8, [sp] and b.ne only read.
        let words = [0xB000_0008, 0xF900_03E8, 0x5400_0001, 0xF940_0509];
        assert_eq!(line(&words, &[], &[]), "ldr x9, [x8, data]");
        // Further back than the block.
        let mut words = vec![0x9100_0529; 40];
        words.insert(0, 0xB000_0008);
        words.push(0xF940_0509);
        assert_eq!(line(&words, &[], &[]), "ldr x9, [x8, data]");
    }

    #[test]
    fn offsets_of_thread_locals() {
        let line = |word: u32, addend: i64| {
            let bytes = word.to_le_bytes().to_vec();
            let image = Image {
                segments: vec![Segment { address: 0x1000, bytes, executable: true, writable: false }],
                thread_offsets: BTreeMap::from([(0x1000, ("own_count".to_owned(), addend))]),
                ..Image::default()
            };
            let function = Function { address: 0x1000, size: 4, name: None };
            let insn = Insn { address: 0x1000, len: 4, flow: Flow::Next, facts: Facts::nothing(Class::Other) };
            text(&image, &function, &insn, &BTreeMap::new())
        };
        assert_eq!(line(0x9140_0109, 0), "add x9, x8, own_count, lsl #12");
        assert_eq!(line(0x9100_0129, 0), "add x9, x9, own_count");
        assert_eq!(line(0xB940_012A, 4), "ldr w10, [x9, own_count+4]");
        assert_eq!(line(0xF900_012A, -8), "str x10, [x9, own_count-8]");
        // Damaged: the relocation is on an instruction that has no such immediate.
        assert_eq!(line(0xD65F_03C0, 0), "ret");
    }

    #[test]
    fn bytes_that_are_no_instruction() {
        assert_eq!(line(&[0xFFFF_FFFF], &[], &[]), ".word 0xffffffff");
        assert_eq!(raw(&[1, 2]), ".byte 0x01, 0x02");
    }

    #[test]
    fn small_immediates_are_decimal() {
        assert_eq!(decimal("#0x9, #-0x8, #0xa, #0x10, s0x1"), "#9, #-8, #0xa, #0x10, s0x1");
        assert_eq!(decimal("0x"), "0x");
    }
}
