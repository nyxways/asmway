//! Instructions as text.

use std::collections::BTreeMap;

use iced_x86::{
    Decoder, DecoderOptions, Formatter, Instruction, IntelFormatter, MemorySizeOptions, Mnemonic, OpKind, Register,
};

use crate::model::{Function, Image, Insn};
use crate::names::display;
use crate::values::Holder;

/// Below this, a displacement without a base register is taken to be a number, also where a segment starts at 0.
const LOWEST_ADDRESS: u64 = 0x1000;

/// One line in Intel syntax, without its address. `labels` names addresses inside the function. Other addresses are
/// given by the display name of what is there, and never as a number that another build would have different.
#[must_use]
pub fn text(image: &Image, function: &Function, insn: &Insn, labels: &BTreeMap<u64, String>) -> String {
    let bytes = image.read(insn.address, usize::from(insn.len)).unwrap_or_default();
    let instruction = Decoder::with_ip(64, bytes, insn.address, DecoderOptions::NONE).decode();
    if instruction.is_invalid() {
        let bytes: Vec<String> = bytes.iter().map(|byte| format!("0x{byte:02x}")).collect();
        return format!("db {}", bytes.join(", "));
    }

    let mut formatter = IntelFormatter::new();
    let options = formatter.options_mut();
    options.set_hex_prefix("0x");
    options.set_hex_suffix("");
    options.set_uppercase_hex(false);
    options.set_space_after_operand_separator(true);
    options.set_memory_size_options(MemorySizeOptions::Minimal);
    options.set_show_branch_size(false);
    // A constant that is moved is more often a bit pattern than a negative number.
    options.set_signed_immediate_operands(instruction.mnemonic() != Mnemonic::Mov);

    let name = |address: u64| name_of(image, function, labels, address);
    let mut line = String::new();
    formatter.format_mnemonic(&instruction, &mut line);
    for operand in 0..formatter.operand_count(&instruction) {
        line.push_str(if operand == 0 { " " } else { ", " });
        let mut written = String::new();
        // It fails only for an operand past the count.
        if formatter.format_operand(&instruction, &mut written, operand).is_err() {
            continue;
        }
        let of_instruction = formatter.get_instruction_operand(&instruction, operand).ok().flatten();
        match of_instruction.map(|at| instruction.op_kind(at)) {
            Some(OpKind::NearBranch16 | OpKind::NearBranch32 | OpKind::NearBranch64) => {
                written = name(instruction.near_branch_target()).unwrap_or_else(|| "[code]".to_owned());
            }
            Some(OpKind::Immediate64) => {
                let value = instruction.immediate64();
                if let Some(name) = name(value) {
                    written = name;
                } else if let Some(kind) = segment_kind(image, value) {
                    written = format!("[{kind}]");
                }
            }
            Some(OpKind::Memory) => {
                if let Some(address) = memory_address(image, &instruction) {
                    let mut inner =
                        name(address).unwrap_or_else(|| segment_kind(image, address).unwrap_or("data").to_owned());
                    let index = instruction.memory_index();
                    if index != Register::None {
                        let scale = instruction.memory_index_scale();
                        inner = format!("{}*{scale}+{inner}", formatter.format_register(index));
                    }
                    // The size before the bracket and the decorators after it stay.
                    if let (Some(open), Some(close)) = (written.find('['), written.rfind(']'))
                        && open < close
                    {
                        written.replace_range(open + 1..close, &inner);
                    }
                }
            }
            _ => {}
        }
        line.push_str(&written);
    }
    line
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

/// The address that the memory operand names by itself, an index aside.
fn memory_address(image: &Image, instruction: &Instruction) -> Option<u64> {
    if instruction.is_ip_rel_memory_operand() {
        return Some(instruction.ip_rel_memory_address());
    }
    let fixed = instruction.memory_base() == Register::None
        && !instruction.is_vsib()
        && !matches!(instruction.memory_segment(), Register::FS | Register::GS);
    let address = instruction.memory_displacement64();
    let known = image.name_at(address).is_some() || segment_kind(image, address).is_some();
    (fixed && address >= LOWEST_ADDRESS && known).then_some(address)
}

/// `packed` picks the width of a vector register.
pub fn register(holder: Holder, packed: u8) -> String {
    match holder {
        Holder::General(reg) => {
            const NAMES: [&str; 16] = [
                "rax", "rcx", "rdx", "rbx", "rsp", "rbp", "rsi", "rdi", "r8", "r9", "r10", "r11", "r12", "r13", "r14",
                "r15",
            ];
            NAMES.get(usize::from(reg.0)).map_or_else(|| format!("r{}", reg.0), |name| (*name).to_owned())
        }
        Holder::Vector(number) => {
            let width = match packed {
                64 => 'z',
                32 => 'y',
                _ => 'x',
            };
            format!("{width}mm{number}")
        }
    }
}

#[cfg(test)]
mod tests {
    use iced_x86::IcedError;
    use iced_x86::code_asm::*;

    use super::*;
    use crate::model::Segment;
    use crate::x86::decode;

    /// The first instruction of `code` at 0x1000, with 16 bytes of data at 0x2000.
    fn line(code: &[u8], names: &[(u64, &str)], labels: &[(u64, &str)]) -> String {
        let segment =
            |address, bytes: &[u8], executable| Segment { address, bytes: bytes.to_vec(), executable, writable: false };
        let image = Image {
            segments: vec![segment(0x1000, code, true), segment(0x2000, &[0; 16], false)],
            names: names.iter().map(|&(address, name)| (address, name.to_owned())).collect(),
            ..Image::default()
        };
        let function = Function { address: 0x1000, size: code.len() as u64, name: None };
        let labels = labels.iter().map(|&(address, label)| (address, label.to_owned())).collect();
        let insns = decode(&image, &function);
        text(&image, &function, insns.first().unwrap(), &labels)
    }

    fn one(build: impl FnOnce(&mut CodeAssembler) -> Result<(), IcedError>) -> String {
        let mut assembler = CodeAssembler::new(64).unwrap();
        build(&mut assembler).unwrap();
        line(&assembler.assemble(0x1000).unwrap(), &[], &[])
    }

    #[test]
    fn operands_and_numbers() {
        let add = one(|a| a.vaddps(ymm0, ymm0, ymmword_ptr(rcx + rax * 4 + 32)));
        assert_eq!(add, "vaddps ymm0, ymm0, [rcx+rax*4+0x20]");
        assert_eq!(one(|a| a.add(eax, 9)), "add eax, 9");
        assert_eq!(one(|a| a.add(rsp, -16)), "add rsp, -0x10");
        assert_eq!(one(|a| a.mov(eax, 0x8000_0000u32)), "mov eax, 0x80000000");
        assert_eq!(one(|a| a.mov(dword_ptr(rax), 1)), "mov dword ptr [rax], 1");
    }

    #[test]
    fn targets_are_names() {
        // call 0x2000
        let call = [0xE8, 0xFB, 0x0F, 0, 0];
        assert_eq!(line(&call, &[(0x2000, "_ZN3foo3bar17h05af221e174051e9E")], &[]), "call foo::bar");
        assert_eq!(line(&call, &[], &[]), "call [code]");
        // jne to itself
        assert_eq!(line(&[0x75, 0xFE], &[], &[(0x1000, ".L1")]), "jne .L1");
        assert_eq!(line(&[0x75, 0xFE], &[], &[]), "jne [code]");
    }

    #[test]
    fn addresses_in_memory_operands() {
        // mov rax, [rip+0xff9], to 0x2000
        let load = [0x48, 0x8B, 0x05, 0xF9, 0x0F, 0, 0];
        assert_eq!(line(&load, &[(0x2000, "table")], &[]), "mov rax, [table]");
        assert_eq!(line(&load, &[], &[]), "mov rax, [data]");
        // lea rax, [rip-7], to itself
        assert_eq!(line(&[0x48, 0x8D, 0x05, 0xF9, 0xFF, 0xFF, 0xFF], &[], &[]), "lea rax, [code]");
        // jmp [rdi*8+0x2000]
        assert!(line(&[0xFF, 0x24, 0xFD, 0, 0x20, 0, 0], &[], &[]).ends_with("[rdi*8+data]"));
        // mov rax, 0x2000 with 8 bytes of immediate
        assert_eq!(line(&[0x48, 0xB8, 0, 0x20, 0, 0, 0, 0, 0, 0], &[], &[]), "mov rax, [data]");
    }

    #[test]
    fn bytes_that_are_no_instruction() {
        assert_eq!(line(&[0x06], &[], &[]), "db 0x06");
        assert_eq!(line(&[0x48], &[], &[]), "db 0x48");
    }
}
