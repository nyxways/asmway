//! The one place that asks which instruction set the code has. The stages after it know none.

use std::collections::BTreeMap;
use std::hash::{DefaultHasher, Hash, Hasher};

use crate::model::{Arch, Family, Function, Image, Insn};
use crate::values::Holder;
use crate::{a64, bytecode, wasm, x86};

/// A number for an operation, for `Facts::kind`.
pub(crate) fn kind(operation: impl Hash) -> u16 {
    let mut hasher = DefaultHasher::new();
    operation.hash(&mut hasher);
    let [low, high, ..] = hasher.finish().to_le_bytes();
    u16::from_le_bytes([low, high])
}

/// The instructions of the function that can be reached, sorted by address.
#[must_use]
pub fn decode(image: &Image, function: &Function) -> Vec<Insn> {
    match image.arch.family() {
        Family::X86 => x86::decode(image, function),
        Family::A64 => a64::decode(image, function),
        Family::Wasm => wasm::decode(image, function),
        Family::Bytecode => bytecode::decode(image, function),
    }
}

/// One instruction in the usual syntax. `labels` names addresses inside the function. An address that can differ between
/// two builds of the same code is not in the text.
#[must_use]
pub fn text(image: &Image, function: &Function, insn: &Insn, labels: &BTreeMap<u64, String>) -> String {
    match image.arch.family() {
        Family::X86 => x86::text(image, function, insn, labels),
        Family::A64 => a64::text(image, function, insn, labels),
        Family::Wasm => wasm::text(image, function, insn, labels),
        Family::Bytecode => bytecode::text(image, function, insn, labels),
    }
}

/// The instructions of one block as lines of text, each with the address of the instruction that it is about. In
/// WebAssembly, operators that only compute are folded into the line of the one that uses them.
#[must_use]
pub fn lines(image: &Image, function: &Function, insns: &[Insn], labels: &BTreeMap<u64, String>) -> Vec<(u64, String)> {
    match image.arch.family() {
        Family::X86 | Family::A64 | Family::Bytecode => {
            insns.iter().map(|insn| (insn.address, text(image, function, insn, labels))).collect()
        }
        Family::Wasm => wasm::statements(image, function, insns, labels),
    }
}

/// When a conditional jump is taken and when it is not, in words. `setter` is the last instruction before it for which
/// `sets_flags` holds.
#[must_use]
pub fn condition(
    image: &Image,
    function: &Function,
    jump: &Insn,
    setter: Option<&Insn>,
    labels: &BTreeMap<u64, String>,
) -> (String, String) {
    match image.arch.family() {
        Family::X86 => {
            let of = |insn: &Insn| x86::text(image, function, insn, labels);
            x86::condition(&of(jump), setter.map(of).as_deref())
        }
        Family::A64 => a64::condition(image, function, jump, setter, labels),
        Family::Wasm => wasm::condition(image, function, jump, setter, labels),
        Family::Bytecode => bytecode::condition(image, function, jump),
    }
}

/// Whether the instruction makes what a conditional jump after it asks for.
#[must_use]
pub fn sets_flags(image: &Image, function: &Function, insn: &Insn) -> bool {
    match image.arch.family() {
        Family::X86 => x86::sets_flags(&x86::text(image, function, insn, &BTreeMap::new())),
        Family::A64 => a64::sets_flags(image, function, insn),
        Family::Wasm => wasm::sets_flags(image, function, insn),
        Family::Bytecode => insn.facts.writes.0 != 0,
    }
}

/// Whether what the instruction does depends on flags that one before it set.
pub(crate) fn reads_flags(image: &Image, function: &Function, insn: &Insn) -> bool {
    match image.arch.family() {
        Family::X86 => x86::reads_flags(image, insn),
        Family::A64 => a64::reads_flags(&a64::text(image, function, insn, &BTreeMap::new())),
        Family::Wasm | Family::Bytecode => false,
    }
}

/// The operation in the text of an instruction.
#[must_use]
pub fn mnemonic(arch: Arch, text: &str) -> &str {
    match arch.family() {
        Family::X86 => x86::mnemonic(text),
        Family::A64 | Family::Wasm | Family::Bytecode => text.split_whitespace().next().unwrap_or_default(),
    }
}

/// The name of a register. `packed` picks the width of a vector register.
#[must_use]
pub fn register(arch: Arch, holder: Holder, packed: u8) -> String {
    match arch.family() {
        Family::X86 => x86::register(holder, packed),
        Family::A64 => a64::register(holder, packed),
        Family::Wasm | Family::Bytecode => wasm::register(holder),
    }
}
