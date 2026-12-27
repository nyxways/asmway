//! What a conditional jump asks, in words.

use iced_x86::{Decoder, DecoderOptions, RflagsBits};

use crate::model::{Image, Insn};

/// When the jump is taken and when it is not. Both are texts of instructions; `setter` set the flags.
pub fn condition(jump: &str, setter: Option<&str>) -> (String, String) {
    in_words(mnemonic(jump), setter)
}

/// Whether an instruction with this text sets flags that a jump can read.
pub fn sets_flags(text: &str) -> bool {
    is_setter(mnemonic(text))
}

/// Whether the instruction asks for a flag that arithmetic sets.
pub fn reads_flags(image: &Image, insn: &Insn) -> bool {
    const ARITHMETIC: u32 =
        RflagsBits::OF | RflagsBits::SF | RflagsBits::ZF | RflagsBits::AF | RflagsBits::CF | RflagsBits::PF;
    let bytes = image.read(insn.address, usize::from(insn.len)).unwrap_or_default();
    Decoder::with_ip(64, bytes, insn.address, DecoderOptions::NONE).decode().rflags_read() & ARITHMETIC != 0
}

/// The mnemonic of an instruction in Intel syntax, past a `lock` or other prefix.
pub fn mnemonic(text: &str) -> &str {
    let prefixes = ["lock", "bnd", "notrack", "rep", "repe", "repne"];
    text.split_whitespace().find(|word| !prefixes.contains(word)).unwrap_or_default()
}

fn is_setter(mnemonic: &str) -> bool {
    matches!(
        mnemonic,
        "cmp"
            | "test"
            | "add"
            | "sub"
            | "and"
            | "or"
            | "xor"
            | "inc"
            | "dec"
            | "neg"
            | "adc"
            | "sbb"
            | "shl"
            | "shr"
            | "sar"
            | "sal"
            | "bt"
            | "bts"
            | "btr"
            | "btc"
            | "bsf"
            | "bsr"
            | "tzcnt"
            | "lzcnt"
            | "popcnt"
            | "andn"
            | "blsr"
            | "blsi"
            | "blsmsk"
            | "bzhi"
            | "imul"
            | "mul"
            | "xadd"
            | "cmpxchg"
            | "ptest"
            | "vptest"
            | "comiss"
            | "comisd"
            | "ucomiss"
            | "ucomisd"
            | "vcomiss"
            | "vcomisd"
            | "vucomiss"
            | "vucomisd"
    ) || mnemonic.starts_with("kortest")
        || mnemonic.starts_with("ktest")
}

/// When a jump is taken and when it is not, from its mnemonic and the instruction that set the flags.
fn in_words(jump: &str, setter: Option<&str>) -> (String, String) {
    // The comparison of the jump, the opposite one, and whether it reads the numbers as signed.
    let relation = match jump {
        "je" | "jz" => Some(("==", "!=", false)),
        "jne" | "jnz" => Some(("!=", "==", false)),
        "jb" | "jc" | "jnae" => Some(("<", ">=", false)),
        "jae" | "jnb" | "jnc" => Some((">=", "<", false)),
        "jbe" | "jna" => Some(("<=", ">", false)),
        "ja" | "jnbe" => Some((">", "<=", false)),
        "jl" | "jnge" => Some(("<", ">=", true)),
        "jge" | "jnl" => Some((">=", "<", true)),
        "jle" | "jng" => Some(("<=", ">", true)),
        "jg" | "jnle" => Some((">", "<=", true)),
        "js" => Some(("< 0", ">= 0", false)),
        "jns" => Some((">= 0", "< 0", false)),
        _ => None,
    };
    let Some(setter) = setter else { return (jump.to_owned(), format!("not {jump}")) };
    let fallback = || (format!("{jump} after `{setter}`"), format!("not {jump} after `{setter}`"));
    let Some((yes, no, signed)) = relation else { return fallback() };
    let kind = mnemonic(setter);
    let operands = setter.split_once(kind).map_or("", |(_, rest)| rest);
    let mut operands = operands.split(',').map(str::trim);
    let (Some(a), b) = (operands.next(), operands.next()) else { return fallback() };
    let sign = yes.ends_with(" 0");
    let equality = matches!(yes, "==" | "!=");
    let note = if signed { " (signed)" } else { "" };
    let both = |left: &str, right: &str| (format!("{left} {yes} {right}{note}"), format!("{left} {no} {right}{note}"));
    match (kind, b) {
        (
            "cmp" | "comiss" | "comisd" | "ucomiss" | "ucomisd" | "vcomiss" | "vcomisd" | "vucomiss" | "vucomisd",
            Some(b),
        ) => {
            if sign {
                (format!("{a} - {b} {yes}"), format!("{a} - {b} {no}"))
            } else {
                both(a, b)
            }
        }
        // `test` clears the carry and the overflow, so these compare the result with 0.
        ("test", Some(b)) => {
            let value = if a == b { a.to_owned() } else { format!("{a} & {b}") };
            if sign {
                (format!("{value} {yes}"), format!("{value} {no}"))
            } else if equality || signed {
                both(&value, "0")
            } else {
                fallback()
            }
        }
        ("add" | "sub" | "and" | "or" | "xor" | "inc" | "dec" | "neg" | "shl" | "shr" | "sar", _)
            if sign || equality =>
        {
            let after = |relation: &str| {
                let zero = if sign { "" } else { " 0" };
                format!("{a} {relation}{zero} (after `{setter}`)")
            };
            (after(yes), after(no))
        }
        // The borrow of a subtraction is the unsigned comparison of what it started with.
        ("sub", Some(b)) if !signed => {
            let (yes, no) = both(a, b);
            (format!("{yes} (before `{setter}`)"), format!("{no} (before `{setter}`)"))
        }
        _ => fallback(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pair(yes: &str, no: &str) -> (String, String) {
        (yes.to_owned(), no.to_owned())
    }

    #[test]
    fn conditions_from_the_flag_setting_instruction() {
        assert_eq!(condition("je", Some("cmp rdx,0")), pair("rdx == 0", "rdx != 0"));
        assert_eq!(condition("jb", Some("cmp rax, rcx")), pair("rax < rcx", "rax >= rcx"));
        assert_eq!(condition("jg", Some("cmp eax,5")), pair("eax > 5 (signed)", "eax <= 5 (signed)"));
        assert_eq!(condition("jne", Some("test rdx,rdx")), pair("rdx != 0", "rdx == 0"));
        assert_eq!(condition("je", Some("test al,1")), pair("al & 1 == 0", "al & 1 != 0"));
        assert_eq!(condition("js", Some("test rax,rax")), pair("rax < 0", "rax >= 0"));
        assert_eq!(condition("jne", Some("dec rcx")), pair("rcx != 0 (after `dec rcx`)", "rcx == 0 (after `dec rcx`)"));
        assert_eq!(
            condition("jb", Some("sub rax,8")),
            pair("rax < 8 (before `sub rax,8`)", "rax >= 8 (before `sub rax,8`)")
        );
    }

    #[test]
    fn conditions_that_cannot_be_put_in_words() {
        assert_eq!(condition("jp", Some("cmp a,b")), pair("jp after `cmp a,b`", "not jp after `cmp a,b`"));
        assert_eq!(condition("je", None), pair("je", "not je"));
        assert_eq!(condition("", Some("")), pair(" after ``", "not  after ``"));
    }
}
