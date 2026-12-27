//! What a conditional jump asks, in words.

use std::collections::BTreeMap;

use yaxpeax_arm::armv8::a64::{Opcode, Operand};

use super::text::{decimal, decoded, text};
use crate::model::{Function, Image, Insn};

/// The system register that holds the flags.
const NZCV: u16 = 0x5a10;

/// See `isa::condition`.
pub fn condition(
    image: &Image,
    function: &Function,
    jump: &Insn,
    setter: Option<&Insn>,
    labels: &BTreeMap<u64, String>,
) -> (String, String) {
    let line = text(image, function, jump, labels);
    let name = line.split_whitespace().next().unwrap_or_default();
    let unknown = || (name.to_owned(), format!("not {name}"));
    let Some(jumped) = decoded(image, jump.address) else { return unknown() };
    match (jumped.opcode, jumped.operands) {
        (Opcode::CBZ, [register, ..]) => (format!("{register} == 0"), format!("{register} != 0")),
        (Opcode::CBNZ, [register, ..]) => (format!("{register} != 0"), format!("{register} == 0")),
        (Opcode::TBZ, [register, Operand::Imm16(bit), ..]) => {
            (format!("bit {bit} of {register} is 0"), format!("bit {bit} of {register} is 1"))
        }
        (Opcode::TBNZ, [register, Operand::Imm16(bit), ..]) => {
            (format!("bit {bit} of {register} is 1"), format!("bit {bit} of {register} is 0"))
        }
        (Opcode::Bcc(code) | Opcode::BCcc(code), _) => {
            let Some(setter) = setter else { return unknown() };
            let written = text(image, function, setter, labels);
            in_words(code, image, setter, &written)
                .unwrap_or_else(|| (format!("{name} after `{written}`"), format!("not {name} after `{written}`")))
        }
        _ => unknown(),
    }
}

/// `None`: the two cannot be put in words.
fn in_words(code: u8, image: &Image, setter: &Insn, written: &str) -> Option<(String, String)> {
    let instruction = decoded(image, setter.address)?;
    let [first, second, third, _] = instruction.operands;
    if matches!(instruction.opcode, Opcode::FCMP | Opcode::FCMPE) {
        // "Less" and "greater or equal" leave out what happens to a NaN, as for the other instruction sets.
        let (yes, no) = match code {
            0 => ("==", "!="),
            1 => ("!=", "=="),
            2 | 5 | 10 => (">=", "<"),
            3 | 4 | 11 => ("<", ">="),
            8 | 12 => (">", "<="),
            9 | 13 => ("<=", ">"),
            _ => return None,
        };
        let (a, b) = (shown(first)?, shown(second)?);
        return Some((format!("{a} {yes} {b}"), format!("{a} {no} {b}")));
    }

    // The comparison of the jump, the opposite one, and whether it reads the numbers as signed.
    let (yes, no, signed) = match code {
        0 => ("==", "!=", false),
        1 => ("!=", "==", false),
        2 => (">=", "<", false),
        3 => ("<", ">=", false),
        4 => ("< 0", ">= 0", false),
        5 => (">= 0", "< 0", false),
        8 => (">", "<=", false),
        9 => ("<=", ">", false),
        10 => (">=", "<", true),
        11 => ("<", ">=", true),
        12 => (">", "<=", true),
        13 => ("<=", ">", true),
        _ => return None,
    };
    let sign = yes.ends_with(" 0");
    let equality = matches!(yes, "==" | "!=");
    let note = if signed { " (signed)" } else { "" };
    let both = |left: &str, right: &str| (format!("{left} {yes} {right}{note}"), format!("{left} {no} {right}{note}"));
    let of_one = |value: &str| (format!("{value} {yes}"), format!("{value} {no}"));
    let discarded = matches!(first, Operand::Register(_, 31));
    // What the flags say of a result that is kept: its sign, and whether it is 0.
    let after = || {
        if discarded || !(sign || equality) {
            return None;
        }
        let zero = if sign { "" } else { " 0" };
        let words = |relation: &str| format!("{first} {relation}{zero} (after `{written}`)");
        Some((words(yes), words(no)))
    };
    match instruction.opcode {
        Opcode::SUBS if discarded => {
            let (a, b) = (shown(second)?, shown(third)?);
            Some(if sign { of_one(&format!("{a} - {b}")) } else { both(&a, &b) })
        }
        // The borrow and the signed overflow of a subtraction make these the comparison of what it started with.
        Opcode::SUBS if !(sign || equality) => {
            let (yes, no) = both(&shown(second)?, &shown(third)?);
            Some((format!("{yes} (before `{written}`)"), format!("{no} (before `{written}`)")))
        }
        Opcode::ADDS if discarded && (sign || equality) => {
            let sum = format!("{} + {}", shown(second)?, shown(third)?);
            Some(if sign { of_one(&sum) } else { both(&sum, "0") })
        }
        // Compilers compare with a negative number by adding its opposite, which gives the same flags unless it is 0.
        Opcode::ADDS if discarded && matches!(third, Operand::Immediate(1..) | Operand::ImmShift(1.., _)) => {
            Some(both(&shown(second)?, &format!("-{}", shown(third)?)))
        }
        // `tst` clears the carry and the overflow, so these compare the result with 0.
        Opcode::ANDS if discarded && (sign || equality || signed) => {
            let (a, b) = (shown(second)?, shown(third)?);
            let value = if a == b { a } else { format!("{a} & {b}") };
            Some(if sign { of_one(&value) } else { both(&value, "0") })
        }
        Opcode::SUBS | Opcode::ADDS | Opcode::ANDS | Opcode::BICS | Opcode::ADCS | Opcode::SBCS => after(),
        _ => None,
    }
}

/// An operand of a comparison: a register, maybe shifted, or a number.
fn shown(operand: Operand) -> Option<String> {
    let written = match operand {
        Operand::Nothing => return None,
        Operand::ImmShift(value, shift) => {
            let value = u64::from(value).checked_shl(u32::from(shift))?;
            if value < 10 { value.to_string() } else { format!("{value:#x}") }
        }
        _ => decimal(&operand.to_string()),
    };
    Some(written.strip_prefix('#').unwrap_or(&written).replace(", ", " "))
}

/// See `isa::sets_flags`.
pub fn sets_flags(image: &Image, function: &Function, insn: &Insn) -> bool {
    // Which instruction it is does not depend on where it is.
    let _ = function;
    let Some(instruction) = decoded(image, insn.address) else { return false };
    match instruction.opcode {
        Opcode::MSR => matches!(instruction.operands, [Operand::SystemReg(NZCV), ..]),
        opcode => matches!(
            opcode,
            Opcode::SUBS
                | Opcode::ADDS
                | Opcode::ANDS
                | Opcode::BICS
                | Opcode::ADCS
                | Opcode::SBCS
                | Opcode::SUBPS
                | Opcode::CCMP
                | Opcode::CCMN
                | Opcode::FCMP
                | Opcode::FCMPE
                | Opcode::FCCMP
                | Opcode::FCCMPE
                | Opcode::RMIF
                | Opcode::SETF8
                | Opcode::SETF16
        ),
    }
}

/// Whether an instruction with this text asks for flags.
pub fn reads_flags(text: &str) -> bool {
    let word = text.split_whitespace().next().unwrap_or_default();
    word.starts_with("b.")
        || word.starts_with("bc.")
        || matches!(
            word,
            "csel"
                | "cset"
                | "csetm"
                | "csinc"
                | "csinv"
                | "csneg"
                | "cinc"
                | "cinv"
                | "cneg"
                | "ccmp"
                | "ccmn"
                | "adc"
                | "adcs"
                | "sbc"
                | "sbcs"
                | "ngc"
                | "ngcs"
                | "fcsel"
                | "fccmp"
                | "fccmpe"
                | "mrs"
                | "cfinv"
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Class, Facts, Flow, Segment};

    /// An image with the setter at 0x1000 and the jump at 0x1004.
    fn image(setter: u32, jump: u32) -> Image {
        let bytes = [setter.to_le_bytes(), jump.to_le_bytes()].concat();
        let segments = vec![Segment { address: 0x1000, bytes, executable: true, writable: false }];
        Image { segments, ..Image::default() }
    }

    fn insn(address: u64) -> Insn {
        Insn { address, len: 4, flow: Flow::Next, facts: Facts::nothing(Class::Other) }
    }

    fn words(setter: Option<u32>, jump: u32) -> (String, String) {
        let image = image(setter.unwrap_or(0), jump);
        let function = Function { address: 0x1000, size: 8, name: None };
        let first = insn(0x1000);
        condition(&image, &function, &insn(0x1004), setter.map(|_| &first), &BTreeMap::new())
    }

    fn pair(yes: &str, no: &str) -> (String, String) {
        (yes.to_owned(), no.to_owned())
    }

    const B_EQ: u32 = 0x5400_0000;
    const B_NE: u32 = 0x5400_0001;
    const B_LO: u32 = 0x5400_0003;
    const B_GT: u32 = 0x5400_000C;

    #[test]
    fn comparisons() {
        // cmp x8, x9
        assert_eq!(words(Some(0xEB09_011F), B_LO), pair("x8 < x9", "x8 >= x9"));
        assert_eq!(words(Some(0xEB09_011F), B_GT), pair("x8 > x9 (signed)", "x8 <= x9 (signed)"));
        // cmp x6, #0x18
        assert_eq!(words(Some(0xF100_60DF), B_EQ), pair("x6 == 0x18", "x6 != 0x18"));
        // tst x1, x1
        assert_eq!(words(Some(0xEA01_003F), B_NE), pair("x1 != 0", "x1 == 0"));
        // fcmp s0, s1
        assert_eq!(words(Some(0x1E21_2000), B_GT), pair("s0 > s1", "s0 <= s1"));
    }

    #[test]
    fn after_a_subtraction() {
        // subs x15, x15, #4
        let subs = Some(0xF100_11EF);
        assert_eq!(
            words(subs, B_NE),
            pair("x15 != 0 (after `subs x15, x15, #4`)", "x15 == 0 (after `subs x15, x15, #4`)")
        );
        assert_eq!(
            words(subs, B_LO),
            pair("x15 < 4 (before `subs x15, x15, #4`)", "x15 >= 4 (before `subs x15, x15, #4`)")
        );
        assert_eq!(
            words(subs, B_GT),
            pair("x15 > 4 (signed) (before `subs x15, x15, #4`)", "x15 <= 4 (signed) (before `subs x15, x15, #4`)")
        );
    }

    #[test]
    fn a_negative_number() {
        // cmn w0, #1
        let cmn = Some(0x3100_041F);
        assert_eq!(words(cmn, B_GT), pair("w0 > -1 (signed)", "w0 <= -1 (signed)"));
        assert_eq!(words(cmn, B_LO), pair("w0 < -1", "w0 >= -1"));
        assert_eq!(words(cmn, B_EQ), pair("w0 + 1 == 0", "w0 + 1 != 0"));
    }

    #[test]
    fn jumps_on_a_register() {
        assert_eq!(words(None, 0xB400_0006), pair("x6 == 0", "x6 != 0"));
        assert_eq!(words(None, 0x3500_0006), pair("w6 != 0", "w6 == 0"));
        assert_eq!(words(None, 0x3618_0008), pair("bit 3 of w8 is 0", "bit 3 of w8 is 1"));
        assert_eq!(words(None, 0x3718_0008), pair("bit 3 of w8 is 1", "bit 3 of w8 is 0"));
    }

    #[test]
    fn what_cannot_be_put_in_words() {
        assert_eq!(words(None, B_EQ), pair("b.eq", "not b.eq"));
        // ccmp x2, x19, #2, lo
        let both = words(Some(0xFA53_3042), B_LO);
        assert_eq!(both.0, "b.lo after `ccmp x2, x19, #2, lo`");
        assert_eq!(both.1, "not b.lo after `ccmp x2, x19, #2, lo`");
    }

    #[test]
    fn which_instructions_set_flags() {
        let function = Function { address: 0x1000, size: 8, name: None };
        let sets = |word| sets_flags(&image(word, 0), &function, &insn(0x1000));
        assert!(sets(0xEB09_011F));
        assert!(sets(0x1E21_2000));
        // add x9, x9, #1, and no instruction
        assert!(!sets(0x9100_0529));
        assert!(!sets(0xFFFF_FFFF));
    }
}
