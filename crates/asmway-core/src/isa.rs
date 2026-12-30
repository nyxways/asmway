//! The one place that asks which instruction set the code has. The stages after it know none.

use std::collections::BTreeMap;
use std::hash::{DefaultHasher, Hash, Hasher};

use crate::model::{Arch, Function, Image, Insn};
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
    match image.arch {
        Arch::X86_64 => x86::decode(image, function),
        Arch::Aarch64 => a64::decode(image, function),
        Arch::Wasm => wasm::decode(image, function),
        Arch::Jvm | Arch::Cil | Arch::Dxil | Arch::SpirV => bytecode::decode(image, function),
    }
}

/// One instruction in the usual syntax. `labels` names addresses inside the function. An address that can differ between
/// two builds of the same code is not in the text.
#[must_use]
pub fn text(image: &Image, function: &Function, insn: &Insn, labels: &BTreeMap<u64, String>) -> String {
    match image.arch {
        Arch::X86_64 => x86::text(image, function, insn, labels),
        Arch::Aarch64 => a64::text(image, function, insn, labels),
        Arch::Wasm => wasm::text(image, function, insn, labels),
        Arch::Jvm | Arch::Cil | Arch::Dxil | Arch::SpirV => bytecode::text(image, function, insn, labels),
    }
}

/// The instructions of one block as lines of text, each with the address of the instruction that it is about. In
/// WebAssembly, operators that only compute are folded into the line of the one that uses them.
#[must_use]
pub fn lines(image: &Image, function: &Function, insns: &[Insn], labels: &BTreeMap<u64, String>) -> Vec<(u64, String)> {
    match image.arch {
        Arch::X86_64 | Arch::Aarch64 | Arch::Jvm | Arch::Cil | Arch::Dxil | Arch::SpirV => {
            insns.iter().map(|insn| (insn.address, text(image, function, insn, labels))).collect()
        }
        Arch::Wasm => wasm::statements(image, function, insns, labels),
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
    match image.arch {
        Arch::X86_64 => {
            let of = |insn: &Insn| x86::text(image, function, insn, labels);
            x86::condition(&of(jump), setter.map(of).as_deref())
        }
        Arch::Aarch64 => a64::condition(image, function, jump, setter, labels),
        Arch::Wasm => wasm::condition(image, function, jump, setter, labels),
        Arch::Jvm | Arch::Cil | Arch::Dxil | Arch::SpirV => bytecode::condition(image, function, jump),
    }
}

/// Whether the instruction makes what a conditional jump after it asks for.
#[must_use]
pub fn sets_flags(image: &Image, function: &Function, insn: &Insn) -> bool {
    match image.arch {
        Arch::X86_64 => x86::sets_flags(&x86::text(image, function, insn, &BTreeMap::new())),
        Arch::Aarch64 => a64::sets_flags(image, function, insn),
        Arch::Wasm => wasm::sets_flags(image, function, insn),
        Arch::Jvm | Arch::Cil | Arch::Dxil | Arch::SpirV => insn.facts.writes.0 != 0,
    }
}

/// Whether what the instruction does depends on flags that one before it set.
pub(crate) fn reads_flags(image: &Image, function: &Function, insn: &Insn) -> bool {
    match image.arch {
        Arch::X86_64 => x86::reads_flags(image, insn),
        Arch::Aarch64 => a64::reads_flags(&a64::text(image, function, insn, &BTreeMap::new())),
        Arch::Wasm | Arch::Jvm | Arch::Cil | Arch::Dxil | Arch::SpirV => false,
    }
}

/// The operation in the text of an instruction.
#[must_use]
pub fn mnemonic(arch: Arch, text: &str) -> &str {
    match arch {
        Arch::X86_64 => x86::mnemonic(text),
        Arch::Aarch64 | Arch::Wasm | Arch::Jvm | Arch::Cil | Arch::Dxil | Arch::SpirV => {
            text.split_whitespace().next().unwrap_or_default()
        }
    }
}

/// The name of a register. `packed` picks the width of a vector register.
#[must_use]
pub fn register(arch: Arch, holder: Holder, packed: u8) -> String {
    match arch {
        Arch::X86_64 => x86::register(holder, packed),
        Arch::Aarch64 => a64::register(holder, packed),
        Arch::Wasm | Arch::Jvm | Arch::Cil | Arch::Dxil | Arch::SpirV => wasm::register(holder),
    }
}
