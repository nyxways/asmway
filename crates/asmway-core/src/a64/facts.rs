//! What one instruction does.

use yaxpeax_arm::armv8::a64::{Instruction, Opcode, Operand, SIMDSizeCode, ShiftStyle, SizeCode};

use crate::model::{Class, Facts, FrameAddress, Mem, Reg, RegSet, Sum, VecSet};

/// What AAPCS64 lets a callee overwrite: x0 to x18 and x30, in the numbers of the model.
const CALL_WRITES: RegSet = RegSet(0xe007_ffcf);
/// v0 to v7 and v16 to v31. A callee keeps the low halves of v8 to v15.
const CALL_VECTOR_WRITES: VecSet = VecSet(0xffff_00ff);

/// The register of the model for a register number of an instruction. 31 is sp where the operand can be sp, and
/// otherwise xzr, which is no register.
pub(super) fn register(number: u8, sp: bool) -> Option<Reg> {
    match number {
        4 => Some(Reg(31)),
        5 => Some(Reg(29)),
        29 => Some(Reg::BP),
        31 => sp.then_some(Reg::SP),
        _ => Some(Reg(number)),
    }
}

/// The register of a number in debug information, where 31 is sp.
pub(crate) fn register_number(number: u8) -> Option<Reg> {
    if number < 32 { register(number, true) } else { None }
}

/// The number that an instruction has for the register. sp is 31.
pub(super) fn number(reg: Reg) -> u8 {
    match reg.0 {
        4 => 31,
        5 => 29,
        29 => 5,
        31 => 4,
        other => other,
    }
}

/// Everything but the flow. `address` is where the instruction is, for operands that are relative to it.
pub(super) fn facts(insn: &Instruction, address: u64) -> Facts {
    let clears = clears_itself(insn);
    let class = if clears { Class::Move } else { class(insn) };
    let mut facts = Facts::nothing(class);
    // A nop or a prefetch can name registers that no later stage may count as used.
    if class == Class::Nothing {
        return facts;
    }
    registers(insn, clears, &mut facts);
    if is_call(insn.opcode) {
        facts.writes = facts.writes.union(CALL_WRITES);
        facts.vectors_written = CALL_VECTOR_WRITES;
    }
    // A return that checks the pointer names no operand.
    if matches!(insn.opcode, Opcode::RETAA | Opcode::RETAB) {
        facts.reads.add(Reg(30));
    }
    // As on x86-64, zeroing a vector register does not make the code around it packed.
    let zeroes = clears || (insn.opcode == Opcode::MOVI && immediate(insn.operands.into_iter().nth(1)) == Some(0));
    if !zeroes {
        facts.packed = packed(insn, class);
    }
    facts.mem = mem(insn, address);
    facts.kind = crate::isa::kind(std::mem::discriminant(&insn.opcode));

    if let Some(sum) = sum(insn).or_else(|| writeback(insn)) {
        if sum.to != Reg::SP {
            facts.sets = Some(sum);
        } else if sum.base == Some(Reg::SP) && sum.index.is_none() {
            facts.sp_change = sum.disp;
        }
    }
    facts.frame_address = frame_address(insn);
    facts
}

fn index_register(number: u16, sp: bool) -> Option<Reg> {
    u8::try_from(number).ok().and_then(|number| register(number, sp))
}

/// The general register that an operand is, if it is one by itself.
fn general(operand: Operand) -> Option<Reg> {
    match operand {
        Operand::Register(_, n) => index_register(n, false),
        Operand::RegisterOrSP(_, n) => index_register(n, true),
        _ => None,
    }
}

/// sp or x29, when the operand is one of them.
fn frame(operand: Operand) -> Option<Reg> {
    let reg = match operand {
        Operand::RegShift(_, _, _, n) => index_register(n, false),
        _ => general(operand),
    };
    reg.filter(|&reg| reg == Reg::SP || reg == Reg::BP)
}

fn immediate(operand: Option<Operand>) -> Option<i64> {
    match operand? {
        Operand::Immediate(value) => Some(i64::from(value)),
        Operand::Imm16(value) => Some(i64::from(value)),
        Operand::Imm64(value) => Some(value.cast_signed()),
        Operand::ImmShift(value, shift) => u64::from(value).checked_shl(u32::from(shift)).map(u64::cast_signed),
        _ => None,
    }
}

fn is_zero_register(operand: Operand) -> bool {
    matches!(operand, Operand::Register(_, 31))
}

/// Two source operands that are one register, unshifted.
fn same_register(first: Operand, second: Operand) -> bool {
    use Operand as P;
    match (first, second) {
        (P::Register(_, a), P::Register(_, b) | P::RegShift(ShiftStyle::LSL, 0, _, b)) => a == b,
        (P::SIMDRegister(_, a), P::SIMDRegister(_, b)) => a == b,
        (P::SIMDRegisterElements(_, a, _), P::SIMDRegisterElements(_, b, _)) => a == b,
        _ => false,
    }
}

/// Instructions that give zero when both sources are one register.
fn clears_itself(insn: &Instruction) -> bool {
    let [_, first, second, _] = insn.operands;
    matches!(insn.opcode, Opcode::EOR | Opcode::SUB | Opcode::BIC) && same_register(first, second)
}

fn registers(insn: &Instruction, clears: bool, facts: &mut Facts) {
    for (at, operand) in insn.operands.into_iter().enumerate() {
        // The sources of an instruction that clears do not count.
        if clears && at > 0 {
            break;
        }
        let (read, write) = role(insn.opcode, at);
        match operand {
            Operand::Register(..) | Operand::RegisterOrSP(..) => {
                if let Some(reg) = general(operand) {
                    if read {
                        facts.reads.add(reg);
                    }
                    if write {
                        facts.writes.add(reg);
                    }
                }
            }
            Operand::RegisterPair(_, first) => {
                for reg in [first, first.wrapping_add(1)].into_iter().filter_map(|n| index_register(n, false)) {
                    if read {
                        facts.reads.add(reg);
                    }
                    if write {
                        facts.writes.add(reg);
                    }
                }
            }
            Operand::RegShift(_, _, _, n) => {
                if let Some(reg) = index_register(n, false) {
                    facts.reads.add(reg);
                }
            }
            Operand::RegRegOffset(base, index, ..) => {
                for reg in [index_register(base, true), index_register(index, false)].into_iter().flatten() {
                    facts.reads.add(reg);
                }
            }
            Operand::RegPreIndex(base, _, writeback) => {
                if let Some(reg) = index_register(base, true) {
                    facts.reads.add(reg);
                    if writeback {
                        facts.writes.add(reg);
                    }
                }
            }
            Operand::RegPostIndex(base, _) => {
                if let Some(reg) = index_register(base, true) {
                    facts.reads.add(reg);
                    facts.writes.add(reg);
                }
            }
            Operand::RegPostIndexReg(base, index) => {
                if let Some(reg) = index_register(base, true) {
                    facts.reads.add(reg);
                    facts.writes.add(reg);
                }
                if let Some(reg) = index_register(index, false) {
                    facts.reads.add(reg);
                }
            }
            Operand::SIMDRegister(_, n) | Operand::SIMDRegisterElements(_, n, _) => {
                let read = read || (write && keeps_some(insn));
                vectors(facts, n, 1, read, write);
            }
            // A lane leaves the other lanes as they were.
            Operand::SIMDRegisterElementsLane(_, n, ..) | Operand::SIMDRegisterElementsMultipleLane(_, n, ..) => {
                vectors(facts, n, 1, read || write, write);
            }
            Operand::SIMDRegisterGroup(_, first, _, count) => vectors(facts, first, count, read, write),
            Operand::SIMDRegisterGroupLane(first, _, count, _) => {
                vectors(facts, first, count, read || write, write);
            }
            _ => {}
        }
    }
}

/// `count` registers from `first` on. v0 comes after v31.
fn vectors(facts: &mut Facts, first: u16, count: u8, read: bool, write: bool) {
    for offset in 0..u16::from(count.min(4)) {
        let Ok(number) = u8::try_from(first.wrapping_add(offset) % 32) else { continue };
        if read {
            facts.vectors_read.add(number);
        }
        if write {
            facts.vectors_written.add(number);
        }
    }
}

/// Whether the register operand at `at` is read, and whether it is written. A base of an address is not asked here.
fn role(opcode: Opcode, at: usize) -> (bool, bool) {
    use Opcode as O;
    const READ: (bool, bool) = (true, false);
    const WRITE: (bool, bool) = (false, true);
    const BOTH: (bool, bool) = (true, true);
    match opcode {
        // The first register gets the status.
        O::STXR | O::STXRB | O::STXRH | O::STXP | O::STLXR | O::STLXRB | O::STLXRH | O::STLXP => {
            if at == 0 {
                WRITE
            } else {
                READ
            }
        }
        O::STR
        | O::STRB
        | O::STRH
        | O::STRW
        | O::STUR
        | O::STURB
        | O::STURH
        | O::STTR
        | O::STTRB
        | O::STTRH
        | O::STP
        | O::STNP
        | O::STLR
        | O::STLRB
        | O::STLRH
        | O::STLLR
        | O::STLLRB
        | O::STLLRH
        | O::STLUR
        | O::STLURB
        | O::STLURH
        | O::ST1
        | O::ST2
        | O::ST3
        | O::ST4
        | O::B
        | O::Bcc(_)
        | O::BCcc(_)
        | O::BR
        | O::BL
        | O::BLR
        | O::BRAA
        | O::BRAAZ
        | O::BRAB
        | O::BRABZ
        | O::BLRAA
        | O::BLRAAZ
        | O::BLRAB
        | O::BLRABZ
        | O::RET
        | O::CBZ
        | O::CBNZ
        | O::TBZ
        | O::TBNZ
        | O::CCMP
        | O::CCMN
        | O::FCMP
        | O::FCMPE
        | O::FCCMP
        | O::FCCMPE
        | O::MSR
        | O::SYS(_) => READ,
        O::LDP | O::LDPSW | O::LDNP | O::LDXP | O::LDAXP => {
            if at < 2 {
                WRITE
            } else {
                READ
            }
        }
        O::SWP(_)
        | O::SWPB(_)
        | O::SWPH(_)
        | O::LDADD(_)
        | O::LDADDB(_)
        | O::LDADDH(_)
        | O::LDCLR(_)
        | O::LDCLRB(_)
        | O::LDCLRH(_)
        | O::LDEOR(_)
        | O::LDEORB(_)
        | O::LDEORH(_)
        | O::LDSET(_)
        | O::LDSETB(_)
        | O::LDSETH(_)
        | O::LDSMAX(_)
        | O::LDSMAXB(_)
        | O::LDSMAXH(_)
        | O::LDSMIN(_)
        | O::LDSMINB(_)
        | O::LDSMINH(_)
        | O::LDUMAX(_)
        | O::LDUMAXB(_)
        | O::LDUMAXH(_)
        | O::LDUMIN(_)
        | O::LDUMINB(_)
        | O::LDUMINH(_) => {
            if at == 1 {
                WRITE
            } else {
                READ
            }
        }
        O::CAS(_) | O::CASB(_) | O::CASH(_) | O::CASP(_) => {
            if at == 0 {
                BOTH
            } else {
                READ
            }
        }
        O::MOVK | O::BFM => {
            if at == 0 {
                BOTH
            } else {
                READ
            }
        }
        _ => {
            if at == 0 {
                WRITE
            } else {
                READ
            }
        }
    }
}

/// Whether what the vector destination held before is part of the result.
fn keeps_some(insn: &Instruction) -> bool {
    use Opcode as O;
    // With an immediate, these change bits of the destination.
    if matches!(insn.opcode, O::ORR | O::BIC) {
        let [_, second, ..] = insn.operands;
        return matches!(second, Operand::ImmShift(..));
    }
    matches!(
        insn.opcode,
        O::FMLA
            | O::FMLS
            | O::FMLAL
            | O::FMLAL2
            | O::FMLSL
            | O::FMLSL2
            | O::FCMLA
            | O::MLA
            | O::MLS
            | O::SMLAL
            | O::SMLAL2
            | O::SMLSL
            | O::SMLSL2
            | O::UMLAL
            | O::UMLAL2
            | O::UMLSL
            | O::UMLSL2
            | O::SQDMLAL
            | O::SQDMLAL2
            | O::SQDMLSL
            | O::SQDMLSL2
            | O::SQRDMLAH
            | O::SQRDMLSH
            | O::SDOT
            | O::UDOT
            | O::BSL
            | O::BIT
            | O::BIF
            | O::SSRA
            | O::SRSRA
            | O::USRA
            | O::URSRA
            | O::SRI
            | O::SLI
            | O::SADALP
            | O::UADALP
            | O::SABA
            | O::UABA
            | O::SABAL
            | O::SABAL2
            | O::UABAL
            | O::UABAL2
            | O::SUQADD
            | O::USQADD
            | O::XTN2
            | O::SQXTN2
            | O::UQXTN2
            | O::SQXTUN2
            | O::SHRN2
            | O::RSHRN2
            | O::SQSHRN2
            | O::SQRSHRN2
            | O::SQSHRUN2
            | O::SQRSHRUN2
            | O::UQSHRN2
            | O::UQRSHRN2
            | O::FCVTN2
            | O::FCVTXN2
            | O::ADDHN2
            | O::SUBHN2
            | O::RADDHN2
            | O::RSUBHN2
            | O::TBX
            | O::AESE
            | O::AESD
            | O::SHA1C
            | O::SHA1P
            | O::SHA1M
            | O::SHA1SU0
            | O::SHA1SU1
            | O::SHA256H
            | O::SHA256H2
            | O::SHA256SU0
            | O::SHA256SU1
            | O::SHA512H
            | O::SHA512H2
            | O::SHA512SU0
            | O::SHA512SU1
    )
}

fn is_call(opcode: Opcode) -> bool {
    use Opcode as O;
    matches!(opcode, O::BL | O::BLR | O::BLRAA | O::BLRAAZ | O::BLRAB | O::BLRABZ)
}

fn element_bytes(size: SIMDSizeCode) -> u8 {
    match size {
        SIMDSizeCode::B => 1,
        SIMDSizeCode::H => 2,
        SIMDSizeCode::S => 4,
        SIMDSizeCode::D => 8,
        SIMDSizeCode::Q => 16,
    }
}

/// The bytes of a register operand, 0 for any other operand.
fn width(operand: Operand) -> u16 {
    let bytes = |size: SizeCode| match size {
        SizeCode::W => 4,
        SizeCode::X => 8,
    };
    match operand {
        Operand::Register(size, _) | Operand::RegisterOrSP(size, _) => bytes(size),
        Operand::RegisterPair(size, _) => 2 * bytes(size),
        Operand::SIMDRegister(size, _) => u16::from(element_bytes(size)),
        _ => 0,
    }
}

/// What a load or a store of the registers of a list moves. `one_element`: each register gets or gives one element.
fn list_bytes(operand: Operand, one_element: bool) -> u16 {
    match operand {
        Operand::SIMDRegisterGroup(data, _, element, count) => {
            u16::from(element_bytes(if one_element { element } else { data })) * u16::from(count)
        }
        Operand::SIMDRegisterGroupLane(_, element, count, _) => u16::from(element_bytes(element)) * u16::from(count),
        _ => 0,
    }
}

/// How many bytes of memory the instruction works on, whether it reads them and whether it writes them.
fn transfer(insn: &Instruction) -> Option<(u16, bool, bool)> {
    use Opcode as O;
    let [first, second, third, _] = insn.operands;
    let load = |size| Some((size, true, false));
    let store = |size| Some((size, false, true));
    let update = |size| Some((size, true, true));
    match insn.opcode {
        O::LDRB
        | O::LDRSB
        | O::LDURB
        | O::LDURSB
        | O::LDTRB
        | O::LDTRSB
        | O::LDARB
        | O::LDLARB
        | O::LDAXRB
        | O::LDXRB
        | O::LDAPRB
        | O::LDAPURB
        | O::LDAPURSB => load(1),
        O::LDRH
        | O::LDRSH
        | O::LDURH
        | O::LDURSH
        | O::LDTRH
        | O::LDTRSH
        | O::LDARH
        | O::LDLARH
        | O::LDAXRH
        | O::LDXRH
        | O::LDAPRH
        | O::LDAPURH
        | O::LDAPURSH => load(2),
        O::LDRSW | O::LDURSW | O::LDTRSW | O::LDAPURSW => load(4),
        O::LDR | O::LDUR | O::LDTR | O::LDAR | O::LDLAR | O::LDXR | O::LDAXR | O::LDAPR | O::LDAPUR => {
            load(width(first))
        }
        O::LDRAA | O::LDRAB => load(8),
        O::LDP | O::LDNP | O::LDXP | O::LDAXP => load(width(first) + width(second)),
        // Two words, each into a whole register.
        O::LDPSW => load(8),
        O::LD1 | O::LD2 | O::LD3 | O::LD4 => load(list_bytes(first, false)),
        O::LD1R | O::LD2R | O::LD3R | O::LD4R => load(list_bytes(first, true)),
        O::STRB | O::STURB | O::STTRB | O::STLRB | O::STLLRB | O::STLURB => store(1),
        O::STRH | O::STURH | O::STTRH | O::STLRH | O::STLLRH | O::STLURH => store(2),
        O::STR | O::STRW | O::STUR | O::STTR | O::STLR | O::STLLR | O::STLUR => store(width(first)),
        O::STXRB | O::STLXRB => store(1),
        O::STXRH | O::STLXRH => store(2),
        O::STXR | O::STLXR => store(width(second)),
        O::STP | O::STNP => store(width(first) + width(second)),
        O::STXP | O::STLXP => store(width(second) + width(third)),
        O::ST1 | O::ST2 | O::ST3 | O::ST4 => store(list_bytes(first, false)),
        O::SWPB(_)
        | O::CASB(_)
        | O::LDADDB(_)
        | O::LDCLRB(_)
        | O::LDEORB(_)
        | O::LDSETB(_)
        | O::LDSMAXB(_)
        | O::LDSMINB(_)
        | O::LDUMAXB(_)
        | O::LDUMINB(_) => update(1),
        O::SWPH(_)
        | O::CASH(_)
        | O::LDADDH(_)
        | O::LDCLRH(_)
        | O::LDEORH(_)
        | O::LDSETH(_)
        | O::LDSMAXH(_)
        | O::LDSMINH(_)
        | O::LDUMAXH(_)
        | O::LDUMINH(_) => update(2),
        O::SWP(_)
        | O::CAS(_)
        | O::LDADD(_)
        | O::LDCLR(_)
        | O::LDEOR(_)
        | O::LDSET(_)
        | O::LDSMAX(_)
        | O::LDSMIN(_)
        | O::LDUMAX(_)
        | O::LDUMIN(_) => update(width(first)),
        // The width of a pair is already that of both registers.
        O::CASP(_) => update(width(first)),
        _ => None,
    }
}

fn mem(insn: &Instruction, address: u64) -> Option<Mem> {
    let (size, read, write) = transfer(insn)?;
    let at = |base, index, scale, disp| Some(Mem { base, index, scale, disp, size, read, write });
    insn.operands.into_iter().find_map(|operand| match operand {
        Operand::RegPreIndex(base, offset, _) => at(index_register(base, true), None, 1, i64::from(offset)),
        Operand::RegPostIndex(base, _) | Operand::RegPostIndexReg(base, _) => {
            at(index_register(base, true), None, 1, 0)
        }
        Operand::RegRegOffset(base, index, _, _, amount) => {
            let scale = 1_u8.checked_shl(u32::from(amount)).unwrap_or(1);
            at(index_register(base, true), index_register(index, false), scale, 0)
        }
        // A literal load.
        Operand::PCOffset(offset) => at(None, None, 1, address.wrapping_add_signed(offset).cast_signed()),
        _ => None,
    })
}

/// `to = base + index * scale`, where a register that is added once and alone becomes the base.
fn scaled(to: Reg, base: Option<Reg>, index: Option<Reg>, scale: i64) -> Sum {
    match index {
        Some(_) if base.is_none() && scale == 1 => Sum { to, base: index, index: None, scale, disp: 0 },
        Some(_) => Sum { to, base, index, scale, disp: 0 },
        None => Sum { to, base, index: None, scale: 1, disp: 0 },
    }
}

/// `first + sign * second`, for a second operand that is a constant or a register that is shifted left or extended from
/// 32 bits.
fn added(to: Reg, first: Option<Reg>, second: Operand, sign: i64) -> Option<Sum> {
    use ShiftStyle as S;
    if let Some(value) = immediate(Some(second)) {
        return Some(Sum { to, base: first, index: None, scale: 1, disp: value.wrapping_mul(sign) });
    }
    let Operand::RegShift(style, amount, _, n) = second else { return None };
    if !matches!(style, S::LSL | S::UXTW | S::SXTW | S::UXTX | S::SXTX) {
        return None;
    }
    let scale = 1_i64.checked_shl(u32::from(amount))?.wrapping_mul(sign);
    Some(scaled(to, first, index_register(n, false), scale))
}

/// What arithmetic, a move or a shift sets a register to. That register can be the stack pointer.
fn sum(insn: &Instruction) -> Option<Sum> {
    use Opcode as O;
    let [to, first, second, third] = insn.operands;
    let reg = general(to)?;
    let bits: i64 = if width(to) == 4 { 32 } else { 64 };
    // A write of 32 bits clears the upper half.
    let constant = |value: i64| {
        let disp = if bits == 32 { value & 0xffff_ffff } else { value };
        Sum { to: reg, base: None, index: None, scale: 1, disp }
    };
    match insn.opcode {
        _ if clears_itself(insn) => Some(constant(0)),
        O::ADD | O::ADDS => added(reg, general(first), second, 1),
        O::SUB | O::SUBS => added(reg, general(first), second, -1),
        // mov of a register or of a constant.
        O::ORR if is_zero_register(first) => added(reg, None, second, 1),
        O::MOVZ => immediate(Some(first)).map(constant),
        O::MOVN => immediate(Some(first)).map(|value| constant(!value)),
        // lsl by a constant.
        O::UBFM => {
            let (rotate, last) = (immediate(Some(second))?, immediate(Some(third))?);
            if last.checked_add(1) != Some(rotate) {
                return None;
            }
            let shift = u32::try_from(bits.checked_sub(rotate)?).ok()?;
            Some(scaled(reg, None, general(first), 1_i64.checked_shl(shift)?))
        }
        _ => None,
    }
}

/// What an address that writes back sets its base to.
fn writeback(insn: &Instruction) -> Option<Sum> {
    insn.operands.into_iter().find_map(|operand| {
        let (base, index, disp) = match operand {
            Operand::RegPreIndex(base, offset, true) | Operand::RegPostIndex(base, offset) => {
                (base, None, i64::from(offset))
            }
            Operand::RegPostIndexReg(base, index) => (base, index_register(index, false), 0),
            _ => return None,
        };
        index_register(base, true).map(|to| Sum { to, base: Some(to), index, scale: 1, disp })
    })
}

fn frame_address(insn: &Instruction) -> Option<FrameAddress> {
    use Opcode as O;
    let [to, first, second, _] = insn.operands;
    match insn.opcode {
        O::ADD | O::SUB => match frame(first) {
            // Moving sp itself makes no address.
            Some(Reg::SP) if general(to) == Some(Reg::SP) => None,
            Some(base) => {
                let value = immediate(Some(second));
                let offset = if insn.opcode == O::SUB { value.map(i64::wrapping_neg) } else { value };
                Some(FrameAddress { base, offset })
            }
            None if insn.opcode == O::ADD => frame(second).map(|base| FrameAddress { base, offset: None }),
            None => None,
        },
        // mov from x29.
        O::ORR if is_zero_register(first) && matches!(second, Operand::RegShift(ShiftStyle::LSL, 0, ..)) => {
            frame(second).map(|base| FrameAddress { base, offset: Some(0) })
        }
        _ => None,
    }
}

/// The bytes that a packed instruction works on: 8 or 16, or 0 for a scalar one.
fn packed(insn: &Instruction, class: Class) -> u8 {
    let shuffle = class == Class::Shuffle;
    let of = |operand: Operand| match operand {
        Operand::SIMDRegisterElements(data, ..) | Operand::SIMDRegisterGroup(data, ..) => element_bytes(data),
        Operand::SIMDRegister(SIMDSizeCode::Q, _) => 16,
        // An element as one source of scalar arithmetic does not make it packed.
        Operand::SIMDRegisterElementsLane(data, ..) if shuffle => element_bytes(data),
        Operand::SIMDRegisterGroupLane(..) => 16,
        _ => 0,
    };
    insn.operands.into_iter().map(of).max().unwrap_or(0)
}

fn class(insn: &Instruction) -> Class {
    use Opcode as O;
    let [to, first, second, third] = insn.operands;
    let vector = matches!(to, Operand::SIMDRegister(..) | Operand::SIMDRegisterElements(..));
    // One result from the elements of one register.
    let across = matches!(to, Operand::SIMDRegister(..)) && matches!(first, Operand::SIMDRegisterElements(..));
    match insn.opcode {
        O::ADDP
        | O::FADDP
        | O::SMAXP
        | O::SMINP
        | O::UMAXP
        | O::UMINP
        | O::FMAXP
        | O::FMINP
        | O::FMAXNMP
        | O::FMINMNP
        | O::FMINNMP
            if across =>
        {
            Class::Shuffle
        }

        O::MOVN
        | O::MOVK
        | O::MOVZ
        | O::ADR
        | O::ADRP
        | O::MOVI
        | O::MVNI
        | O::LD1
        | O::LD2
        | O::LD3
        | O::LD4
        | O::ST1
        | O::ST2
        | O::ST3
        | O::ST4
            if !matches!(to, Operand::SIMDRegisterGroupLane(..)) =>
        {
            Class::Move
        }
        O::LD1 | O::LD2 | O::LD3 | O::LD4 | O::ST1 | O::ST2 | O::ST3 | O::ST4 => Class::Shuffle,

        O::FCSEL | O::SWP(_) | O::SWPB(_) | O::SWPH(_) => Class::Move,
        O::CSEL | O::CSINC | O::CSINV | O::CSNEG => {
            if is_zero_register(first) && is_zero_register(second) {
                Class::Compare
            } else {
                Class::Move
            }
        }
        O::FMOV => {
            if matches!(to, Operand::SIMDRegisterElementsLane(..))
                || matches!(first, Operand::SIMDRegisterElementsLane(..))
            {
                Class::Shuffle
            } else {
                Class::Move
            }
        }
        O::DUP => {
            if matches!(first, Operand::Register(..)) {
                Class::Move
            } else {
                Class::Shuffle
            }
        }

        O::ORR => {
            if is_zero_register(first) || same_register(first, second) {
                Class::Move
            } else {
                Class::Logic
            }
        }
        O::ADD | O::SUB => {
            let sp = |operand| matches!(operand, Operand::RegisterOrSP(_, 31));
            if immediate(Some(second)) == Some(0) && (sp(to) || sp(first)) { Class::Move } else { Class::IntAdd }
        }
        O::ADDS | O::SUBS => {
            if is_zero_register(to) {
                Class::Compare
            } else {
                Class::IntAdd
            }
        }
        O::ANDS | O::BICS => {
            if is_zero_register(to) {
                Class::Compare
            } else {
                Class::Logic
            }
        }
        // Extensions are these with nothing shifted.
        O::UBFM | O::SBFM => {
            let extends = immediate(Some(second)) == Some(0) && matches!(immediate(Some(third)), Some(7 | 15 | 31));
            if extends { Class::Move } else { Class::Shift }
        }
        O::SSHLL | O::SSHLL2 | O::USHLL | O::USHLL2 => {
            if immediate(Some(second)) == Some(0) {
                Class::Move
            } else {
                Class::Shift
            }
        }

        O::ADC
        | O::ADCS
        | O::SBC
        | O::SBCS
        | O::ADDP
        | O::SADDL
        | O::SADDL2
        | O::SADDW
        | O::SADDW2
        | O::SSUBL
        | O::SSUBL2
        | O::SSUBW
        | O::SSUBW2
        | O::UADDL
        | O::UADDL2
        | O::UADDW
        | O::UADDW2
        | O::USUBL
        | O::USUBL2
        | O::USUBW
        | O::USUBW2
        | O::ADDHN
        | O::ADDHN2
        | O::SUBHN
        | O::SUBHN2
        | O::RADDHN
        | O::RADDHN2
        | O::RSUBHN
        | O::RSUBHN2
        | O::NEG
        | O::ABS
        | O::SQABS
        | O::SQNEG
        | O::SHADD
        | O::UHADD
        | O::SRHADD
        | O::URHADD
        | O::SHSUB
        | O::UHSUB
        | O::SQADD
        | O::UQADD
        | O::SQSUB
        | O::UQSUB
        | O::SUQADD
        | O::USQADD
        | O::SABD
        | O::UABD
        | O::SABA
        | O::UABA
        | O::SABDL
        | O::SABDL2
        | O::UABDL
        | O::UABDL2
        | O::SABAL
        | O::SABAL2
        | O::UABAL
        | O::UABAL2
        | O::SADDLP
        | O::UADDLP
        | O::SADALP
        | O::UADALP
        | O::LDADD(_)
        | O::LDADDB(_)
        | O::LDADDH(_) => Class::IntAdd,

        O::MADD
        | O::MSUB
        | O::SMADDL
        | O::SMSUBL
        | O::UMADDL
        | O::UMSUBL
        | O::SMULH
        | O::UMULH
        | O::MUL
        | O::MLA
        | O::MLS
        | O::PMUL
        | O::PMULL
        | O::PMULL2
        | O::SMULL
        | O::SMULL2
        | O::UMULL
        | O::UMULL2
        | O::SMLAL
        | O::SMLAL2
        | O::SMLSL
        | O::SMLSL2
        | O::UMLAL
        | O::UMLAL2
        | O::UMLSL
        | O::UMLSL2
        | O::SQDMULH
        | O::SQRDMULH
        | O::SQRDMLAH
        | O::SQRDMLSH
        | O::SQDMULL
        | O::SQDMULL2
        | O::SQDMLAL
        | O::SQDMLAL2
        | O::SQDMLSL
        | O::SQDMLSL2
        | O::SDOT
        | O::UDOT => Class::IntMul,

        O::UDIV | O::SDIV => Class::IntDiv,

        O::AND
        | O::ORN
        | O::EOR
        | O::EON
        | O::BIC
        | O::NOT
        | O::BSL
        | O::BIT
        | O::BIF
        | O::EOR3
        | O::BCAX
        | O::BFM
        | O::CNT
        | O::CLZ
        | O::CLS
        | O::RBIT
        | O::FABS
        | O::FNEG
        | O::CRC32B
        | O::CRC32H
        | O::CRC32W
        | O::CRC32X
        | O::CRC32CB
        | O::CRC32CH
        | O::CRC32CW
        | O::CRC32CX
        | O::AESE
        | O::AESD
        | O::AESMC
        | O::AESIMC
        | O::LDCLR(_)
        | O::LDCLRB(_)
        | O::LDCLRH(_)
        | O::LDEOR(_)
        | O::LDEORB(_)
        | O::LDEORH(_)
        | O::LDSET(_)
        | O::LDSETB(_)
        | O::LDSETH(_) => Class::Logic,

        // Swapping bytes of a general register is bit work; in a vector register it moves elements.
        O::REV | O::REV16 | O::REV32 | O::REV64 => {
            if vector {
                Class::Shuffle
            } else {
                Class::Logic
            }
        }

        O::EXTR
        | O::LSLV
        | O::LSRV
        | O::ASRV
        | O::RORV
        | O::SHL
        | O::SHLL
        | O::SHLL2
        | O::SSHL
        | O::USHL
        | O::SRSHL
        | O::URSHL
        | O::SQSHL
        | O::UQSHL
        | O::SQRSHL
        | O::UQRSHL
        | O::SQSHLU
        | O::SSHR
        | O::USHR
        | O::SRSHR
        | O::URSHR
        | O::SSRA
        | O::USRA
        | O::SRSRA
        | O::URSRA
        | O::SRI
        | O::SLI
        | O::SHRN
        | O::SHRN2
        | O::RSHRN
        | O::RSHRN2
        | O::SQSHRN
        | O::SQSHRN2
        | O::SQRSHRN
        | O::SQRSHRN2
        | O::SQSHRUN
        | O::SQSHRUN2
        | O::SQRSHRUN
        | O::SQRSHRUN2
        | O::UQSHRN
        | O::UQSHRN2
        | O::UQRSHRN
        | O::UQRSHRN2 => Class::Shift,

        O::FADD | O::FSUB | O::FADDP | O::FABD | O::FCADD => Class::FloatAdd,
        O::FMUL | O::FNMUL | O::FMULX => Class::FloatMul,
        O::FDIV => Class::FloatDiv,
        O::FMADD
        | O::FMSUB
        | O::FNMADD
        | O::FNMSUB
        | O::FMLA
        | O::FMLS
        | O::FMLAL
        | O::FMLAL2
        | O::FMLSL
        | O::FMLSL2
        | O::FCMLA
        | O::FRECPS
        | O::FRSQRTS => Class::FloatFused,
        O::FSQRT
        | O::FRINTN
        | O::FRINTP
        | O::FRINTM
        | O::FRINTZ
        | O::FRINTA
        | O::FRINTX
        | O::FRINTI
        | O::FRINT32Z
        | O::FRINT32X
        | O::FRINT64Z
        | O::FRINT64X
        | O::FRECPE
        | O::FRECPX
        | O::FRSQRTE => Class::FloatOther,

        O::SCVTF
        | O::UCVTF
        | O::FCVT
        | O::BFCVT
        | O::FCVTZS
        | O::FCVTZU
        | O::FCVTNS
        | O::FCVTNU
        | O::FCVTPS
        | O::FCVTPU
        | O::FCVTMS
        | O::FCVTMU
        | O::FCVTAS
        | O::FCVTAU
        | O::FCVTN
        | O::FCVTN2
        | O::FCVTL
        | O::FCVTL2
        | O::FCVTXN
        | O::FCVTXN2
        | O::FJCVTZS => Class::Convert,

        O::CCMP
        | O::CCMN
        | O::FCMP
        | O::FCMPE
        | O::FCCMP
        | O::FCCMPE
        | O::CMEQ
        | O::CMGT
        | O::CMGE
        | O::CMHI
        | O::CMHS
        | O::CMLT
        | O::CMLE
        | O::CMTST
        | O::FCMEQ
        | O::FCMGE
        | O::FCMGT
        | O::FCMLT
        | O::FCMLE
        | O::FACGE
        | O::FACGT
        | O::SMAX
        | O::SMIN
        | O::UMAX
        | O::UMIN
        | O::SMAXP
        | O::SMINP
        | O::UMAXP
        | O::UMINP
        | O::FMAX
        | O::FMIN
        | O::FMAXNM
        | O::FMINNM
        | O::FMAXP
        | O::FMINP
        | O::FMAXNMP
        | O::FMINMNP
        | O::FMINNMP
        | O::LDSMAX(_)
        | O::LDSMAXB(_)
        | O::LDSMAXH(_)
        | O::LDSMIN(_)
        | O::LDSMINB(_)
        | O::LDSMINH(_)
        | O::LDUMAX(_)
        | O::LDUMAXB(_)
        | O::LDUMAXH(_)
        | O::LDUMIN(_)
        | O::LDUMINB(_)
        | O::LDUMINH(_) => Class::Compare,

        O::EXT
        | O::INS
        | O::UMOV
        | O::SMOV
        | O::UZP1
        | O::UZP2
        | O::TRN1
        | O::TRN2
        | O::ZIP1
        | O::ZIP2
        | O::TBL
        | O::TBX
        | O::XTN
        | O::XTN2
        | O::SQXTN
        | O::SQXTN2
        | O::UQXTN
        | O::UQXTN2
        | O::SQXTUN
        | O::SQXTUN2
        | O::ADDV
        | O::SADDLV
        | O::UADDLV
        | O::SMAXV
        | O::SMINV
        | O::UMAXV
        | O::UMINV
        | O::FMAXV
        | O::FMINV
        | O::FMAXNMV
        | O::FMINNMV => Class::Shuffle,

        O::B
        | O::Bcc(_)
        | O::BCcc(_)
        | O::BR
        | O::BL
        | O::BLR
        | O::BRAA
        | O::BRAAZ
        | O::BRAB
        | O::BRABZ
        | O::BLRAA
        | O::BLRAAZ
        | O::BLRAB
        | O::BLRABZ
        | O::RET
        | O::RETAA
        | O::RETAB
        | O::ERET
        | O::ERETAA
        | O::ERETAB
        | O::CBZ
        | O::CBNZ
        | O::TBZ
        | O::TBNZ
        | O::BRK
        | O::HLT
        | O::UDF => Class::Control,

        // Hints, among them nop and bti, and the signing of the return address that a prologue and an epilogue do.
        O::HINT
        | O::ISB
        | O::PRFM
        | O::PRFUM
        | O::PACIASP
        | O::PACIAZ
        | O::PACIBSP
        | O::PACIBZ
        | O::AUTIASP
        | O::AUTIAZ
        | O::AUTIBSP
        | O::AUTIBZ => Class::Nothing,

        // What is left of the loads and stores.
        _ => {
            if transfer(insn).is_some() {
                Class::Move
            } else {
                Class::Other
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use yaxpeax_arch::{Decoder, U8Reader};
    use yaxpeax_arm::armv8::a64::InstDecoder;

    use super::*;
    use crate::model::Step;

    fn one(word: u32) -> Facts {
        let bytes = word.to_le_bytes();
        let insn = InstDecoder::default().decode(&mut U8Reader::new(&bytes)).unwrap();
        facts(&insn, 0x1000)
    }

    fn regs(numbers: &[u8]) -> RegSet {
        let mut set = RegSet::default();
        for &number in numbers {
            set.add(register(number, true).unwrap());
        }
        set
    }

    fn vecs(numbers: &[u8]) -> VecSet {
        let mut set = VecSet::default();
        for &number in numbers {
            set.add(number);
        }
        set
    }

    fn mem_at(base: u8, disp: i64, size: u16, read: bool) -> Option<Mem> {
        Some(Mem { base: register(base, true), index: None, scale: 1, disp, size, read, write: !read })
    }

    #[test]
    fn register_numbers() {
        assert_eq!(register(31, true), Some(Reg::SP));
        assert_eq!(register(31, false), None);
        assert_eq!(register(29, false), Some(Reg::BP));
        assert_eq!((register(4, false), register(5, false)), (Some(Reg(31)), Some(Reg(29))));
        for n in 0..32 {
            assert_eq!(number(register(n, true).unwrap()), n);
        }
    }

    #[test]
    fn pairs_and_writeback() {
        // stp x29, x30, [sp, #-16]!
        let push = one(0xa9bf_7bfd);
        assert_eq!((push.class, push.mem), (Class::Move, mem_at(31, -16, 16, false)));
        assert_eq!((push.sp_change, push.step()), (-16, None));
        assert_eq!((push.reads, push.writes), (regs(&[29, 30, 31]), regs(&[31])));
        // ldp x29, x30, [sp], #16
        let pop = one(0xa8c1_7bfd);
        assert_eq!((pop.mem, pop.sp_change), (mem_at(31, 0, 16, true), 16));
        assert_eq!((pop.reads, pop.writes), (regs(&[31]), regs(&[29, 30, 31])));
        // ldp q0, q1, [x0]
        let pair = one(0xad40_0400);
        assert_eq!((pair.packed, pair.mem), (16, mem_at(0, 0, 32, true)));
        assert_eq!((pair.vectors_written, pair.step()), (vecs(&[0, 1]), None));
        // ldr q0, [x9], #16
        let post = one(0x3cc1_0520);
        assert_eq!((post.class, post.packed, post.mem), (Class::Move, 16, mem_at(9, 0, 16, true)));
        assert_eq!(post.step(), Some(Step { reg: Reg(9), by: 16 }));
        assert_eq!((post.reads, post.writes, post.vectors_written), (regs(&[9]), regs(&[9]), vecs(&[0])));
        // ld1 { v0.4s, v1.4s }, [x0], #32
        let list = one(0x4cdf_a800);
        assert_eq!((list.packed, list.mem, list.vectors_written), (16, mem_at(0, 0, 32, true), vecs(&[0, 1])));
        assert_eq!(list.step(), Some(Step { reg: Reg(0), by: 32 }));
    }

    #[test]
    fn addresses() {
        // ldr w16, [x15, x9, lsl #2]
        let load = one(0xb869_79f0);
        let (base, index) = (register(15, true), register(9, false));
        let expected = Mem { base, index, scale: 4, disp: 0, size: 4, read: true, write: false };
        assert_eq!((load.mem, load.reads, load.writes), (Some(expected), regs(&[9, 15]), regs(&[16])));
        // ldr x0, at this address + 8
        let literal = one(0x5800_0040).mem.unwrap();
        assert_eq!((literal.base, literal.disp, literal.size), (None, 0x1008, 8));
        // adrp x0
        let page = one(0x9000_0000);
        assert_eq!((page.class, page.mem, page.writes), (Class::Move, None, regs(&[0])));
        // prfm pldl1keep, [x0]
        assert_eq!(one(0xf980_0000), Facts::nothing(Class::Nothing));
        // nop
        assert_eq!(one(0xd503_201f), Facts::nothing(Class::Nothing));
    }

    #[test]
    fn steps_and_the_stack() {
        // add x8, x8, #4
        assert_eq!(one(0x9100_1108).step(), Some(Step { reg: Reg(8), by: 4 }));
        // subs x6, x6, #4
        let count = one(0xf100_10c6);
        assert_eq!((count.class, count.step()), (Class::IntAdd, Some(Step { reg: Reg(6), by: -4 })));
        // cmp x6, #24
        let compare = one(0xf100_60df);
        assert_eq!((compare.class, compare.writes, compare.step()), (Class::Compare, regs(&[]), None));
        // sub sp, sp, #64
        let sub = one(0xd101_03ff);
        assert_eq!((sub.sp_change, sub.step(), sub.frame_address), (-64, None, None));
        // mov x29, sp
        let frame = one(0x9100_03fd);
        assert_eq!(frame.class, Class::Move);
        assert_eq!(frame.frame_address, Some(FrameAddress { base: Reg::SP, offset: Some(0) }));
        assert_eq!((frame.reads, frame.writes), (regs(&[31]), regs(&[29])));
        // add x0, x29, #8
        let local = one(0x9100_23a0);
        assert_eq!(local.frame_address, Some(FrameAddress { base: Reg::BP, offset: Some(8) }));
    }

    #[test]
    fn general_work() {
        // mov x8, xzr
        let clear = one(0xaa1f_03e8);
        assert_eq!((clear.class, clear.reads, clear.writes), (Class::Move, regs(&[]), regs(&[8])));
        // eor x0, x0, x0
        let eor = one(0xca00_0000);
        assert_eq!((eor.class, eor.reads, eor.writes), (Class::Move, regs(&[]), regs(&[0])));
        // mul x0, x1, x2
        let mul = one(0x9b02_7c20);
        assert_eq!((mul.class, mul.reads, mul.writes), (Class::IntMul, regs(&[1, 2]), regs(&[0])));
        // sdiv x0, x1, x2
        assert_eq!(one(0x9ac2_0c20).class, Class::IntDiv);
        // csel x0, x1, x2, eq
        assert_eq!(one(0x9a82_0020).class, Class::Move);
        // cset w0, eq
        assert_eq!(one(0x1a9f_17e0).class, Class::Compare);
    }

    #[test]
    fn calls_and_returns() {
        // bl
        let call = one(0x9400_0000);
        assert_eq!(call.class, Class::Control);
        assert_eq!(call.writes, regs(&[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 30]));
        assert_eq!((call.reads, call.sp_change), (regs(&[]), 0));
        assert!(call.vectors_written.has(0) && !call.vectors_written.has(8) && call.vectors_written.has(31));
        // blr x8
        assert_eq!(one(0xd63f_0100).reads, regs(&[8]));
        // ret
        let ret = one(0xd65f_03c0);
        assert_eq!((ret.reads, ret.writes), (regs(&[30]), regs(&[])));
    }

    #[test]
    fn atomics_and_exclusives() {
        // ldaddal x1, x2, [x0]
        let add = one(0xf8e1_0002);
        assert_eq!((add.reads, add.writes), (regs(&[0, 1]), regs(&[2])));
        assert!(add.mem.is_some_and(|mem| mem.read && mem.write && mem.size == 8));
        // stxr w2, x1, [x0]
        let store = one(0xc802_7c01);
        assert_eq!((store.reads, store.writes, store.mem), (regs(&[0, 1]), regs(&[2]), mem_at(0, 0, 8, false)));
    }

    #[test]
    fn vector_work() {
        // add v0.4s, v1.4s, v2.4s and the same on 2s
        let add = one(0x4ea2_8420);
        assert_eq!((add.class, add.packed), (Class::IntAdd, 16));
        assert_eq!((add.vectors_read, add.vectors_written), (vecs(&[1, 2]), vecs(&[0])));
        assert_eq!(one(0x0ea2_8420).packed, 8);
        // fadd s0, s1, s2
        let scalar = one(0x1e22_2820);
        assert_eq!((scalar.class, scalar.packed), (Class::FloatAdd, 0));
        // fmla v0.4s, v1.4s, v2.4s
        let fused = one(0x4e22_cc20);
        assert_eq!((fused.class, fused.vectors_read), (Class::FloatFused, vecs(&[0, 1, 2])));
        // fmadd d0, d1, d2, d3
        assert_eq!(one(0x1f42_0c20).vectors_read, vecs(&[1, 2, 3]));
        // movi v0.2d, #0
        let zero = one(0x6f00_e400);
        assert_eq!((zero.class, zero.packed, zero.vectors_written), (Class::Move, 0, vecs(&[0])));
        // addv s0, v1.4s
        let sum = one(0x4eb1_b820);
        assert_eq!((sum.class, sum.packed, sum.vectors_read), (Class::Shuffle, 16, vecs(&[1])));
        // dup v0.4s, w1
        let dup = one(0x4e04_0c20);
        assert_eq!((dup.class, dup.packed, dup.reads), (Class::Move, 16, regs(&[1])));
        // ins v0.s[1], w1
        let insert = one(0x4e0c_1c20);
        assert_eq!((insert.class, insert.packed, insert.reads), (Class::Shuffle, 16, regs(&[1])));
        assert_eq!((insert.vectors_read, insert.vectors_written), (vecs(&[0]), vecs(&[0])));
    }

    #[test]
    fn a_pair_compare_and_swap_moves_two_registers() {
        // casp x0, x1, x2, x3, [x4]
        let wide = one(0x4820_7c82);
        assert!(wide.mem.is_some_and(|mem| mem.read && mem.write && mem.size == 16));
        assert_eq!((wide.reads, wide.writes), (regs(&[0, 1, 2, 3, 4]), regs(&[0, 1])));
        // casp w0, w1, w2, w3, [x4]
        assert_eq!(one(0x0820_7c82).mem.map(|mem| mem.size), Some(8));
    }

    #[test]
    fn minimum_number_pairs_and_complex_add() {
        // fminnmp v0.4s, v1.4s, v2.4s
        let pairs = one(0x6ea2_c420);
        assert_eq!((pairs.class, pairs.packed), (Class::Compare, 16));
        // fminnmp s0, v1.2s
        let across = one(0x7eb0_c820);
        assert_eq!((across.class, across.packed, across.vectors_read), (Class::Shuffle, 8, vecs(&[1])));
        // fcadd v0.4s, v1.4s, v2.4s, #90
        let complex = one(0x6e82_e420);
        assert_eq!((complex.class, complex.packed), (Class::FloatAdd, 16));
    }

    fn sum_of(to: u8, base: Option<u8>, index: Option<u8>, scale: i64, disp: i64) -> Option<Sum> {
        let reg = |number| register(number, true).unwrap();
        Some(Sum { to: reg(to), base: base.map(reg), index: index.map(reg), scale, disp })
    }

    #[test]
    fn copies_and_constants() {
        // mov x0, x1 and mov w0, w1
        assert_eq!(one(0xaa01_03e0).sets, sum_of(0, Some(1), None, 1, 0));
        assert_eq!(one(0x2a01_03e0).sets, sum_of(0, Some(1), None, 1, 0));
        // mov x8, xzr and eor x0, x0, x0
        assert_eq!(one(0xaa1f_03e8).sets, sum_of(8, None, None, 1, 0));
        assert_eq!(one(0xca00_0000).sets, sum_of(0, None, None, 1, 0));
        // movz x0, #1, lsl #16
        assert_eq!(one(0xd2a0_0020).sets, sum_of(0, None, None, 1, 0x1_0000));
        // movn x0, #0 and movn w0, #0
        assert_eq!(one(0x9280_0000).sets, sum_of(0, None, None, 1, -1));
        assert_eq!(one(0x1280_0000).sets, sum_of(0, None, None, 1, 0xffff_ffff));
        // orr x0, xzr, #0x5555555555555555
        assert_eq!(one(0xb200_f3e0).sets, sum_of(0, None, None, 1, 0x5555_5555_5555_5555));
        // add x1, sp, #16
        assert_eq!(one(0x9100_43e1).sets, sum_of(1, Some(31), None, 1, 16));
    }

    #[test]
    fn additions() {
        // add x0, x1, #4 and sub x0, x1, #4
        assert_eq!(one(0x9100_1020).sets, sum_of(0, Some(1), None, 1, 4));
        assert_eq!(one(0xd100_1020).sets, sum_of(0, Some(1), None, 1, -4));
        // add x0, x1, x2 and sub x0, x1, x2
        assert_eq!(one(0x8b02_0020).sets, sum_of(0, Some(1), Some(2), 1, 0));
        assert_eq!(one(0xcb02_0020).sets, sum_of(0, Some(1), Some(2), -1, 0));
        // add x0, x1, x1 and add x0, xzr, x2
        assert_eq!(one(0x8b01_0020).sets, sum_of(0, Some(1), Some(1), 1, 0));
        assert_eq!(one(0x8b02_03e0).sets, sum_of(0, Some(2), None, 1, 0));
        // neg x0, x1
        assert_eq!(one(0xcb01_03e0).sets, sum_of(0, None, Some(1), -1, 0));
        // add x0, x1, x2, lsl #3
        assert_eq!(one(0x8b02_0c20).sets, sum_of(0, Some(1), Some(2), 8, 0));
        // add x0, x1, w2, sxtw #2 and uxtw #2
        assert_eq!(one(0x8b22_c820).sets, sum_of(0, Some(1), Some(2), 4, 0));
        assert_eq!(one(0x8b22_4820).sets, sum_of(0, Some(1), Some(2), 4, 0));
        // add x0, x1, w2, uxtb and add x0, x1, x2, lsr #1
        assert_eq!(one(0x8b22_0020).sets, None);
        assert_eq!(one(0x8b42_0420).sets, None);
    }

    #[test]
    fn shifts_and_writeback() {
        // lsl x0, x1, #3 and lsl w0, w1, #2
        assert_eq!(one(0xd37d_f020).sets, sum_of(0, None, Some(1), 8, 0));
        assert_eq!(one(0x531e_7420).sets, sum_of(0, None, Some(1), 4, 0));
        // lsr x0, x1, #3
        assert_eq!(one(0xd343_fc20).sets, None);
        // str x0, [x1, #-8]!
        assert_eq!(one(0xf81f_8c20).sets, sum_of(1, Some(1), None, 1, -8));
        // ld1 { v0.4s }, [x0], x1
        assert_eq!(one(0x4cc1_7800).sets, sum_of(0, Some(0), Some(1), 1, 0));
    }

    #[test]
    fn what_sets_no_sum() {
        // movk x0, #1, csel x0, x1, x2, eq and ldr x0, [x1]
        for word in [0xf280_0020, 0x9a82_0020, 0xf940_0020] {
            assert_eq!(one(word).sets, None);
        }
        // mov sp, x29
        let restore = one(0x9100_03bf);
        assert_eq!((restore.sets, restore.sp_change), (None, 0));
    }

    #[test]
    fn what_is_no_instruction() {
        assert_eq!(Facts { kind: 0, ..facts(&Instruction::default(), u64::MAX) }, Facts::nothing(Class::Other));
    }
}
