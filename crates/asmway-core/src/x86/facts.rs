//! What one instruction does.

use iced_x86::{
    FlowControl, Instruction, InstructionInfo, InstructionInfoFactory, InstructionInfoOptions, Mnemonic, OpAccess,
    OpKind, Register,
};

use crate::model::{Class, Facts, FrameAddress, Mem, Reg, RegSet, Sum, VecSet};

/// What the System V and the Windows convention both let a callee overwrite: rax, rcx, rdx, r8 to r11.
const CALL_WRITES: RegSet = RegSet(0x0f07);
/// The same for vector registers: xmm0 to xmm5.
const CALL_VECTOR_WRITES: VecSet = VecSet(0x3f);

/// `factory` is kept from one instruction to the next, as each new one costs an allocation.
pub(super) fn facts(insn: &Instruction, factory: &mut InstructionInfoFactory) -> Facts {
    let clears = clears_itself(insn);
    let class = if clears { Class::Move } else { class(insn) };
    let mut facts = Facts {
        class,
        packed: 0,
        mem: None,
        reads: RegSet::default(),
        writes: RegSet::default(),
        sets: None,
        frame_address: None,
        vectors_read: VecSet::default(),
        vectors_written: VecSet::default(),
        sp_change: 0,
        kind: insn.mnemonic() as u16,
    };
    // A nop or a prefetch can name registers that no later stage may count as used.
    if class == Class::Nothing {
        return facts;
    }
    if !clears && !insn.is_string_instruction() && !is_scalar(insn.mnemonic()) {
        facts.packed = vector_width(insn);
    }

    // WHY: implicit operands (div, push, rep, cl, partial writes) are many, and a list of them kept here would go
    // wrong without a sign.
    let info = factory.info_options(insn, InstructionInfoOptions::NO_MEMORY_USAGE);
    for used in info.used_registers() {
        let register = used.register();
        let (read, write) = access(used.access());
        if register.is_vector_register() {
            let Ok(number) = u8::try_from(register.number()) else { continue };
            if write {
                facts.vectors_written.add(number);
            }
            if read || used.access() == OpAccess::CondWrite {
                facts.vectors_read.add(number);
            }
            continue;
        }
        let Some(reg) = general(register) else { continue };
        if write {
            facts.writes.add(reg);
        }
        // A part of a register, or a write that may not happen, leaves some of the old value.
        if read || (write && (register.size() < 4 || used.access() == OpAccess::CondWrite)) {
            facts.reads.add(reg);
        }
    }
    if insn.mnemonic() == Mnemonic::Call {
        facts.writes = facts.writes.union(CALL_WRITES);
        facts.vectors_written = CALL_VECTOR_WRITES;
    }
    // With a mask, the elements it leaves out keep their old value.
    if clears && !insn.has_op_mask() {
        facts.vectors_read = VecSet::default();
    }

    facts.mem = mem(insn, info);
    let sum = sum(insn);
    facts.sets = sum.filter(|sum| sum.to != Reg::SP);
    facts.frame_address = frame_address(insn);
    facts.sp_change = sp_change(insn, sum);
    facts
}

fn general(register: Register) -> Option<Reg> {
    if !register.is_gpr() {
        return None;
    }
    u8::try_from(register.full_register().number()).ok().map(Reg)
}

/// Whether the operand is read, and whether it is written.
fn access(access: OpAccess) -> (bool, bool) {
    match access {
        OpAccess::Read | OpAccess::CondRead => (true, false),
        OpAccess::Write | OpAccess::CondWrite => (false, true),
        OpAccess::ReadWrite | OpAccess::ReadCondWrite => (true, true),
        OpAccess::None | OpAccess::NoMemAccess => (false, false),
    }
}

fn mem(insn: &Instruction, info: &InstructionInfo) -> Option<Mem> {
    // A gather has a vector as its index, and a gs or fs address is no fixed one: `Mem` can say neither.
    if insn.is_vsib()
        || matches!(insn.memory_segment(), Register::FS | Register::GS)
        || matches!(insn.mnemonic(), Mnemonic::Push | Mnemonic::Pop | Mnemonic::Lea)
    {
        return None;
    }
    let operand = (0..insn.op_count()).find(|&i| insn.op_kind(i) == OpKind::Memory)?;
    let (read, write) = access(info.op_access(operand));
    if !read && !write {
        return None;
    }
    Some(Mem {
        base: general(insn.memory_base()),
        index: general(insn.memory_index()),
        scale: u8::try_from(insn.memory_index_scale()).unwrap_or(1),
        // iced gives the target itself for an address relative to rip.
        disp: insn.memory_displacement64().cast_signed(),
        size: u16::try_from(insn.memory_size().size()).unwrap_or(u16::MAX),
        read,
        write,
    })
}

/// An immediate operand, as it counts for the width of the first.
fn constant(insn: &Instruction, operand: u32) -> Option<i64> {
    let value = insn.try_immediate(operand).ok()?.cast_signed();
    // `add eax, -1` in its long form holds 0xffff_ffff.
    Some(if insn.op0_register().size() == 4 { i64::from(value as i32) } else { value })
}

/// The displacement of the address that a `lea` computes.
fn lea_disp(insn: &Instruction) -> i64 {
    let disp = insn.memory_displacement64();
    // Relative to rip it is the target itself. Otherwise 32-bit addressing gives it without its sign.
    if insn.is_ip_rel_memory_operand() { disp.cast_signed() } else { i64::from(disp as i32) }
}

/// The register of 32 or 64 bits that the instruction sets to a sum, the stack pointer included.
fn sum(insn: &Instruction) -> Option<Sum> {
    use Mnemonic as M;
    if insn.op0_kind() != OpKind::Register || insn.op0_register().size() < 4 {
        return None;
    }
    let to = general(insn.op0_register())?;
    let register_at = |operand| match insn.op_kind(operand) {
        OpKind::Register => general(insn.op_register(operand)),
        _ => None,
    };
    let zero = Sum { to, base: None, index: None, scale: 1, disp: 0 };
    let itself = Sum { base: Some(to), ..zero };
    let sum = match insn.mnemonic() {
        M::Xor | M::Sub if clears_itself(insn) => zero,
        M::Mov if insn.op1_kind() == OpKind::Register => Sum { base: Some(register_at(1)?), ..zero },
        // Not `constant`: a 32-bit move fills the upper half with zeros, so the value is the one without a sign.
        M::Mov => Sum { disp: insn.try_immediate(1).ok()?.cast_signed(), ..zero },
        M::Movsxd => Sum { base: Some(register_at(1)?), ..zero },
        M::Add | M::Sub => {
            let sign = if insn.mnemonic() == M::Add { 1 } else { -1 };
            if insn.op1_kind() == OpKind::Register {
                Sum { index: Some(register_at(1)?), scale: sign, ..itself }
            } else {
                Sum { disp: constant(insn, 1)?.wrapping_mul(sign), ..itself }
            }
        }
        M::Inc => Sum { disp: 1, ..itself },
        M::Dec => Sum { disp: -1, ..itself },
        M::Neg => Sum { index: Some(to), scale: -1, ..zero },
        M::Lea => {
            let index = general(insn.memory_index());
            let scale = if index.is_some() { i64::from(insn.memory_index_scale()) } else { 1 };
            Sum { to, base: general(insn.memory_base()), index, scale, disp: lea_disp(insn) }
        }
        M::Shl | M::Sal => {
            // The processor uses only the low bits of the count.
            let bits = if insn.op0_register().size() == 4 { 31 } else { 63 };
            let count = (insn.try_immediate(1).ok()? & bits) as u32;
            Sum { index: Some(to), scale: 1_i64.wrapping_shl(count), ..zero }
        }
        // With one operand it writes rdx and rax, not the operand.
        M::Imul if insn.op_count() == 3 => Sum { index: Some(register_at(1)?), scale: constant(insn, 2)?, ..zero },
        _ => return None,
    };
    // A register that is added once is the base.
    Some(match sum {
        Sum { base: None, index, scale: 1, .. } => Sum { base: index, index: None, ..sum },
        _ => sum,
    })
}

fn frame_address(insn: &Instruction) -> Option<FrameAddress> {
    let of_frame = |register: Register| general(register).filter(|&reg| reg == Reg::SP || reg == Reg::BP);
    match insn.mnemonic() {
        Mnemonic::Lea => match of_frame(insn.memory_base().full_register()) {
            Some(base) => {
                let offset = (insn.memory_index() == Register::None).then(|| lea_disp(insn));
                Some(FrameAddress { base, offset })
            }
            None => of_frame(insn.memory_index()).map(|base| FrameAddress { base, offset: None }),
        },
        Mnemonic::Mov if insn.op1_kind() == OpKind::Register => {
            of_frame(insn.op1_register()).map(|base| FrameAddress { base, offset: Some(0) })
        }
        _ => None,
    }
}

fn sp_change(insn: &Instruction, sum: Option<Sum>) -> i64 {
    let to_rsp = insn.op0_kind() == OpKind::Register && insn.op0_register().full_register() == Register::RSP;
    match insn.mnemonic() {
        Mnemonic::Push | Mnemonic::Pushfq => -8,
        Mnemonic::Pop | Mnemonic::Popfq if !to_rsp => 8,
        // Only a constant added to the stack pointer itself is a known change.
        _ => sum
            .filter(|sum| sum.to == Reg::SP && sum.base == Some(Reg::SP) && sum.index.is_none())
            .map_or(0, |sum| sum.disp),
    }
}

/// The width of the widest vector register among the operands, 0 without one.
fn vector_width(insn: &Instruction) -> u8 {
    let widest = (0..insn.op_count())
        .filter(|&i| insn.op_kind(i) == OpKind::Register)
        .map(|i| insn.op_register(i))
        .filter(|register| register.is_vector_register())
        .map(Register::size)
        .max();
    widest.and_then(|bytes| u8::try_from(bytes).ok()).unwrap_or(0)
}

/// Instructions that give zero when both sources are one register.
fn clears_itself(insn: &Instruction) -> bool {
    use Mnemonic as M;
    let first = match insn.mnemonic() {
        M::Xor | M::Sub | M::Xorps | M::Xorpd | M::Pxor | M::Andnps | M::Andnpd | M::Pandn => 0,
        M::Psubb | M::Psubw | M::Psubd | M::Psubq => 0,
        M::Vxorps | M::Vxorpd | M::Vpxor | M::Vpxord | M::Vpxorq | M::Vandnps | M::Vandnpd | M::Vpandn => 1,
        M::Vpsubb | M::Vpsubw | M::Vpsubd | M::Vpsubq => 1,
        _ => return false,
    };
    let second = first + 1;
    insn.op_kind(first) == OpKind::Register
        && insn.op_kind(second) == OpKind::Register
        && insn.op_register(first) == insn.op_register(second)
}

/// Instructions that can name a vector register and still work on one value.
fn is_scalar(mnemonic: Mnemonic) -> bool {
    use Mnemonic as M;
    matches!(
        mnemonic,
        M::Movss
            | M::Movsd
            | M::Movd
            | M::Movq
            | M::Vmovss
            | M::Vmovsd
            | M::Vmovd
            | M::Vmovq
            | M::Addss
            | M::Addsd
            | M::Subss
            | M::Subsd
            | M::Mulss
            | M::Mulsd
            | M::Divss
            | M::Divsd
            | M::Vaddss
            | M::Vaddsd
            | M::Vsubss
            | M::Vsubsd
            | M::Vmulss
            | M::Vmulsd
            | M::Vdivss
            | M::Vdivsd
            | M::Minss
            | M::Minsd
            | M::Maxss
            | M::Maxsd
            | M::Vminss
            | M::Vminsd
            | M::Vmaxss
            | M::Vmaxsd
            | M::Sqrtss
            | M::Sqrtsd
            | M::Rsqrtss
            | M::Rcpss
            | M::Roundss
            | M::Roundsd
            | M::Vsqrtss
            | M::Vsqrtsd
            | M::Vrsqrtss
            | M::Vrcpss
            | M::Vroundss
            | M::Vroundsd
            | M::Vrndscaless
            | M::Vrndscalesd
            | M::Cmpss
            | M::Cmpsd
            | M::Vcmpss
            | M::Vcmpsd
            | M::Comiss
            | M::Comisd
            | M::Ucomiss
            | M::Ucomisd
            | M::Vcomiss
            | M::Vcomisd
            | M::Vucomiss
            | M::Vucomisd
            | M::Cvtsi2ss
            | M::Cvtsi2sd
            | M::Cvtss2si
            | M::Cvtsd2si
            | M::Cvttss2si
            | M::Cvttsd2si
            | M::Cvtss2sd
            | M::Cvtsd2ss
            | M::Vcvtsi2ss
            | M::Vcvtsi2sd
            | M::Vcvtss2si
            | M::Vcvtsd2si
            | M::Vcvttss2si
            | M::Vcvttsd2si
            | M::Vcvtss2sd
            | M::Vcvtsd2ss
            | M::Vcvtusi2ss
            | M::Vcvtusi2sd
            | M::Vcvtss2usi
            | M::Vcvtsd2usi
            | M::Vcvttss2usi
            | M::Vcvttsd2usi
            | M::Vfmadd132ss
            | M::Vfmadd213ss
            | M::Vfmadd231ss
            | M::Vfmadd132sd
            | M::Vfmadd213sd
            | M::Vfmadd231sd
            | M::Vfmsub132ss
            | M::Vfmsub213ss
            | M::Vfmsub231ss
            | M::Vfmsub132sd
            | M::Vfmsub213sd
            | M::Vfmsub231sd
            | M::Vfnmadd132ss
            | M::Vfnmadd213ss
            | M::Vfnmadd231ss
            | M::Vfnmadd132sd
            | M::Vfnmadd213sd
            | M::Vfnmadd231sd
            | M::Vfnmsub132ss
            | M::Vfnmsub213ss
            | M::Vfnmsub231ss
            | M::Vfnmsub132sd
            | M::Vfnmsub213sd
            | M::Vfnmsub231sd
    )
}

fn class(insn: &Instruction) -> Class {
    use Mnemonic as M;
    // `movsd` and `cmpsd` name string instructions and SSE ones.
    if insn.is_string_instruction() {
        if insn.has_rep_prefix() || insn.has_repne_prefix() {
            return Class::Block;
        }
        return match insn.mnemonic() {
            M::Movsb | M::Movsw | M::Movsd | M::Movsq | M::Stosb | M::Stosw | M::Stosd | M::Stosq => Class::Move,
            M::Lodsb | M::Lodsw | M::Lodsd | M::Lodsq => Class::Move,
            M::Scasb | M::Scasw | M::Scasd | M::Scasq | M::Cmpsb | M::Cmpsw | M::Cmpsd | M::Cmpsq => Class::Compare,
            _ => Class::Other,
        };
    }
    if insn.flow_control() != FlowControl::Next {
        return Class::Control;
    }
    match insn.mnemonic() {
        M::Mov
        | M::Movzx
        | M::Movsx
        | M::Movsxd
        | M::Movbe
        | M::Movnti
        | M::Xchg
        | M::Push
        | M::Pop
        | M::Pushfq
        | M::Popfq
        | M::Leave
        | M::Cbw
        | M::Cwde
        | M::Cdqe
        | M::Cwd
        | M::Cdq
        | M::Cqo
        | M::Cmova
        | M::Cmovae
        | M::Cmovb
        | M::Cmovbe
        | M::Cmove
        | M::Cmovg
        | M::Cmovge
        | M::Cmovl
        | M::Cmovle
        | M::Cmovne
        | M::Cmovno
        | M::Cmovnp
        | M::Cmovns
        | M::Cmovo
        | M::Cmovp
        | M::Cmovs
        | M::Movd
        | M::Movq
        | M::Movss
        | M::Movsd
        | M::Movaps
        | M::Movapd
        | M::Movups
        | M::Movupd
        | M::Movdqa
        | M::Movdqu
        | M::Movlps
        | M::Movlpd
        | M::Movhps
        | M::Movhpd
        | M::Movntps
        | M::Movntpd
        | M::Movntdq
        | M::Movntdqa
        | M::Lddqu
        | M::Movmskps
        | M::Movmskpd
        | M::Pmovmskb
        | M::Maskmovdqu
        | M::Vmovd
        | M::Vmovq
        | M::Vmovss
        | M::Vmovsd
        | M::Vmovaps
        | M::Vmovapd
        | M::Vmovups
        | M::Vmovupd
        | M::Vmovdqa
        | M::Vmovdqu
        | M::Vmovdqa32
        | M::Vmovdqa64
        | M::Vmovdqu8
        | M::Vmovdqu16
        | M::Vmovdqu32
        | M::Vmovdqu64
        | M::Vmovlps
        | M::Vmovlpd
        | M::Vmovhps
        | M::Vmovhpd
        | M::Vmovntps
        | M::Vmovntpd
        | M::Vmovntdq
        | M::Vmovntdqa
        | M::Vlddqu
        | M::Vmovmskps
        | M::Vmovmskpd
        | M::Vpmovmskb
        | M::Vmaskmovps
        | M::Vmaskmovpd
        | M::Vpmaskmovd
        | M::Vpmaskmovq
        | M::Pmovsxbw
        | M::Pmovsxbd
        | M::Pmovsxbq
        | M::Pmovsxwd
        | M::Pmovsxwq
        | M::Pmovsxdq
        | M::Pmovzxbw
        | M::Pmovzxbd
        | M::Pmovzxbq
        | M::Pmovzxwd
        | M::Pmovzxwq
        | M::Pmovzxdq
        | M::Vpmovsxbw
        | M::Vpmovsxbd
        | M::Vpmovsxbq
        | M::Vpmovsxwd
        | M::Vpmovsxwq
        | M::Vpmovsxdq
        | M::Vpmovzxbw
        | M::Vpmovzxbd
        | M::Vpmovzxbq
        | M::Vpmovzxwd
        | M::Vpmovzxwq
        | M::Vpmovzxdq
        | M::Vbroadcastss
        | M::Vbroadcastsd
        | M::Vbroadcastf128
        | M::Vbroadcasti128
        | M::Vpbroadcastb
        | M::Vpbroadcastw
        | M::Vpbroadcastd
        | M::Vpbroadcastq
        | M::Vgatherdps
        | M::Vgatherdpd
        | M::Vgatherqps
        | M::Vgatherqpd
        | M::Vpgatherdd
        | M::Vpgatherdq
        | M::Vpgatherqd
        | M::Vpgatherqq
        | M::Vscatterdps
        | M::Vscatterdpd
        | M::Vscatterqps
        | M::Vscatterqpd
        | M::Vpscatterdd
        | M::Vpscatterdq
        | M::Vpscatterqd
        | M::Vpscatterqq
        | M::Kmovb
        | M::Kmovw
        | M::Kmovd
        | M::Kmovq => Class::Move,

        M::Lea
        | M::Add
        | M::Sub
        | M::Inc
        | M::Dec
        | M::Neg
        | M::Adc
        | M::Sbb
        | M::Adcx
        | M::Adox
        | M::Xadd
        | M::Paddb
        | M::Paddw
        | M::Paddd
        | M::Paddq
        | M::Psubb
        | M::Psubw
        | M::Psubd
        | M::Psubq
        | M::Paddsb
        | M::Paddsw
        | M::Paddusb
        | M::Paddusw
        | M::Psubsb
        | M::Psubsw
        | M::Psubusb
        | M::Psubusw
        | M::Phaddw
        | M::Phaddd
        | M::Phaddsw
        | M::Phsubw
        | M::Phsubd
        | M::Phsubsw
        | M::Pavgb
        | M::Pavgw
        | M::Pabsb
        | M::Pabsw
        | M::Pabsd
        | M::Psignb
        | M::Psignw
        | M::Psignd
        | M::Psadbw
        | M::Mpsadbw
        | M::Vpaddb
        | M::Vpaddw
        | M::Vpaddd
        | M::Vpaddq
        | M::Vpsubb
        | M::Vpsubw
        | M::Vpsubd
        | M::Vpsubq
        | M::Vpaddsb
        | M::Vpaddsw
        | M::Vpaddusb
        | M::Vpaddusw
        | M::Vpsubsb
        | M::Vpsubsw
        | M::Vpsubusb
        | M::Vpsubusw
        | M::Vphaddw
        | M::Vphaddd
        | M::Vphaddsw
        | M::Vphsubw
        | M::Vphsubd
        | M::Vphsubsw
        | M::Vpavgb
        | M::Vpavgw
        | M::Vpabsb
        | M::Vpabsw
        | M::Vpabsd
        | M::Vpabsq
        | M::Vpsignb
        | M::Vpsignw
        | M::Vpsignd
        | M::Vpsadbw
        | M::Vmpsadbw => Class::IntAdd,

        M::Mul
        | M::Imul
        | M::Mulx
        | M::Pmullw
        | M::Pmulld
        | M::Pmulhw
        | M::Pmulhuw
        | M::Pmulhrsw
        | M::Pmuludq
        | M::Pmuldq
        | M::Pmaddwd
        | M::Pmaddubsw
        | M::Pclmulqdq
        | M::Vpmullw
        | M::Vpmulld
        | M::Vpmullq
        | M::Vpmulhw
        | M::Vpmulhuw
        | M::Vpmulhrsw
        | M::Vpmuludq
        | M::Vpmuldq
        | M::Vpmaddwd
        | M::Vpmaddubsw
        | M::Vpclmulqdq
        | M::Vpdpbusd
        | M::Vpdpbusds
        | M::Vpdpwssd
        | M::Vpdpwssds
        | M::Vpmadd52luq
        | M::Vpmadd52huq => Class::IntMul,

        M::Div | M::Idiv => Class::IntDiv,

        M::And
        | M::Or
        | M::Xor
        | M::Not
        | M::Andn
        | M::Bzhi
        | M::Blsi
        | M::Blsr
        | M::Blsmsk
        | M::Bextr
        | M::Pext
        | M::Pdep
        | M::Bts
        | M::Btr
        | M::Btc
        | M::Bsf
        | M::Bsr
        | M::Bswap
        | M::Popcnt
        | M::Lzcnt
        | M::Tzcnt
        | M::Crc32
        | M::Aesenc
        | M::Aesenclast
        | M::Aesdec
        | M::Aesdeclast
        | M::Aesimc
        | M::Aeskeygenassist
        | M::Vaesenc
        | M::Vaesenclast
        | M::Vaesdec
        | M::Vaesdeclast
        | M::Vaesimc
        | M::Vaeskeygenassist
        | M::Pand
        | M::Pandn
        | M::Por
        | M::Pxor
        | M::Andps
        | M::Andpd
        | M::Andnps
        | M::Andnpd
        | M::Orps
        | M::Orpd
        | M::Xorps
        | M::Xorpd
        | M::Vpand
        | M::Vpandn
        | M::Vpor
        | M::Vpxor
        | M::Vpandd
        | M::Vpandq
        | M::Vpandnd
        | M::Vpandnq
        | M::Vpord
        | M::Vporq
        | M::Vpxord
        | M::Vpxorq
        | M::Vandps
        | M::Vandpd
        | M::Vandnps
        | M::Vandnpd
        | M::Vorps
        | M::Vorpd
        | M::Vxorps
        | M::Vxorpd
        | M::Vpternlogd
        | M::Vpternlogq
        | M::Vpopcntb
        | M::Vpopcntw
        | M::Vpopcntd
        | M::Vpopcntq
        | M::Vplzcntd
        | M::Vplzcntq
        | M::Kandw
        | M::Kandb
        | M::Kandd
        | M::Kandq
        | M::Korw
        | M::Korb
        | M::Kord
        | M::Korq
        | M::Kxorw
        | M::Kxorb
        | M::Kxord
        | M::Kxorq
        | M::Knotw
        | M::Knotb
        | M::Knotd
        | M::Knotq => Class::Logic,

        M::Shl
        | M::Shr
        | M::Sar
        | M::Sal
        | M::Rol
        | M::Ror
        | M::Rcl
        | M::Rcr
        | M::Shld
        | M::Shrd
        | M::Rorx
        | M::Sarx
        | M::Shlx
        | M::Shrx
        | M::Psllw
        | M::Pslld
        | M::Psllq
        | M::Psrlw
        | M::Psrld
        | M::Psrlq
        | M::Psraw
        | M::Psrad
        | M::Vpsllw
        | M::Vpslld
        | M::Vpsllq
        | M::Vpsrlw
        | M::Vpsrld
        | M::Vpsrlq
        | M::Vpsraw
        | M::Vpsrad
        | M::Vpsraq
        | M::Vpsllvw
        | M::Vpsllvd
        | M::Vpsllvq
        | M::Vpsrlvw
        | M::Vpsrlvd
        | M::Vpsrlvq
        | M::Vpsravw
        | M::Vpsravd
        | M::Vpsravq
        | M::Vprold
        | M::Vprolq
        | M::Vprord
        | M::Vprorq
        | M::Vprolvd
        | M::Vprolvq
        | M::Vprorvd
        | M::Vprorvq => Class::Shift,

        M::Addss
        | M::Addsd
        | M::Addps
        | M::Addpd
        | M::Subss
        | M::Subsd
        | M::Subps
        | M::Subpd
        | M::Haddps
        | M::Haddpd
        | M::Hsubps
        | M::Hsubpd
        | M::Addsubps
        | M::Addsubpd
        | M::Vaddss
        | M::Vaddsd
        | M::Vaddps
        | M::Vaddpd
        | M::Vsubss
        | M::Vsubsd
        | M::Vsubps
        | M::Vsubpd
        | M::Vhaddps
        | M::Vhaddpd
        | M::Vhsubps
        | M::Vhsubpd
        | M::Vaddsubps
        | M::Vaddsubpd => Class::FloatAdd,

        M::Mulss | M::Mulsd | M::Mulps | M::Mulpd | M::Vmulss | M::Vmulsd | M::Vmulps | M::Vmulpd => Class::FloatMul,

        M::Divss
        | M::Divsd
        | M::Divps
        | M::Divpd
        | M::Rcpss
        | M::Rcpps
        | M::Vdivss
        | M::Vdivsd
        | M::Vdivps
        | M::Vdivpd
        | M::Vrcpss
        | M::Vrcpps
        | M::Vrcp14ps
        | M::Vrcp14pd => Class::FloatDiv,

        M::Dpps
        | M::Dppd
        | M::Vdpps
        | M::Vdppd
        | M::Vfmadd132ss
        | M::Vfmadd213ss
        | M::Vfmadd231ss
        | M::Vfmadd132sd
        | M::Vfmadd213sd
        | M::Vfmadd231sd
        | M::Vfmadd132ps
        | M::Vfmadd213ps
        | M::Vfmadd231ps
        | M::Vfmadd132pd
        | M::Vfmadd213pd
        | M::Vfmadd231pd
        | M::Vfmsub132ss
        | M::Vfmsub213ss
        | M::Vfmsub231ss
        | M::Vfmsub132sd
        | M::Vfmsub213sd
        | M::Vfmsub231sd
        | M::Vfmsub132ps
        | M::Vfmsub213ps
        | M::Vfmsub231ps
        | M::Vfmsub132pd
        | M::Vfmsub213pd
        | M::Vfmsub231pd
        | M::Vfnmadd132ss
        | M::Vfnmadd213ss
        | M::Vfnmadd231ss
        | M::Vfnmadd132sd
        | M::Vfnmadd213sd
        | M::Vfnmadd231sd
        | M::Vfnmadd132ps
        | M::Vfnmadd213ps
        | M::Vfnmadd231ps
        | M::Vfnmadd132pd
        | M::Vfnmadd213pd
        | M::Vfnmadd231pd
        | M::Vfnmsub132ss
        | M::Vfnmsub213ss
        | M::Vfnmsub231ss
        | M::Vfnmsub132sd
        | M::Vfnmsub213sd
        | M::Vfnmsub231sd
        | M::Vfnmsub132ps
        | M::Vfnmsub213ps
        | M::Vfnmsub231ps
        | M::Vfnmsub132pd
        | M::Vfnmsub213pd
        | M::Vfnmsub231pd
        | M::Vfmaddsub132ps
        | M::Vfmaddsub213ps
        | M::Vfmaddsub231ps
        | M::Vfmaddsub132pd
        | M::Vfmaddsub213pd
        | M::Vfmaddsub231pd
        | M::Vfmsubadd132ps
        | M::Vfmsubadd213ps
        | M::Vfmsubadd231ps
        | M::Vfmsubadd132pd
        | M::Vfmsubadd213pd
        | M::Vfmsubadd231pd => Class::FloatFused,

        M::Sqrtss
        | M::Sqrtsd
        | M::Sqrtps
        | M::Sqrtpd
        | M::Rsqrtss
        | M::Rsqrtps
        | M::Roundss
        | M::Roundsd
        | M::Roundps
        | M::Roundpd
        | M::Vsqrtss
        | M::Vsqrtsd
        | M::Vsqrtps
        | M::Vsqrtpd
        | M::Vrsqrtss
        | M::Vrsqrtps
        | M::Vrsqrt14ps
        | M::Vrsqrt14pd
        | M::Vroundss
        | M::Vroundsd
        | M::Vroundps
        | M::Vroundpd
        | M::Vrndscaless
        | M::Vrndscalesd
        | M::Vrndscaleps
        | M::Vrndscalepd => Class::FloatOther,

        M::Cvtsi2ss
        | M::Cvtsi2sd
        | M::Cvtss2si
        | M::Cvtsd2si
        | M::Cvttss2si
        | M::Cvttsd2si
        | M::Cvtss2sd
        | M::Cvtsd2ss
        | M::Cvtdq2ps
        | M::Cvtdq2pd
        | M::Cvtps2dq
        | M::Cvtpd2dq
        | M::Cvttps2dq
        | M::Cvttpd2dq
        | M::Cvtps2pd
        | M::Cvtpd2ps
        | M::Vcvtsi2ss
        | M::Vcvtsi2sd
        | M::Vcvtss2si
        | M::Vcvtsd2si
        | M::Vcvttss2si
        | M::Vcvttsd2si
        | M::Vcvtss2sd
        | M::Vcvtsd2ss
        | M::Vcvtdq2ps
        | M::Vcvtdq2pd
        | M::Vcvtps2dq
        | M::Vcvtpd2dq
        | M::Vcvttps2dq
        | M::Vcvttpd2dq
        | M::Vcvtps2pd
        | M::Vcvtpd2ps
        | M::Vcvtph2ps
        | M::Vcvtps2ph
        | M::Vcvtusi2ss
        | M::Vcvtusi2sd
        | M::Vcvtss2usi
        | M::Vcvtsd2usi
        | M::Vcvttss2usi
        | M::Vcvttsd2usi
        | M::Vcvtudq2ps
        | M::Vcvtudq2pd
        | M::Vcvtps2udq
        | M::Vcvtpd2udq
        | M::Vcvttps2udq
        | M::Vcvttpd2udq
        | M::Vcvtqq2ps
        | M::Vcvtqq2pd
        | M::Vcvtuqq2ps
        | M::Vcvtuqq2pd
        | M::Vcvtps2qq
        | M::Vcvtpd2qq
        | M::Vcvttps2qq
        | M::Vcvttpd2qq
        | M::Vcvttps2uqq
        | M::Vcvttpd2uqq => Class::Convert,

        M::Cmp
        | M::Test
        | M::Bt
        | M::Cmpxchg
        | M::Seta
        | M::Setae
        | M::Setb
        | M::Setbe
        | M::Sete
        | M::Setg
        | M::Setge
        | M::Setl
        | M::Setle
        | M::Setne
        | M::Setno
        | M::Setnp
        | M::Setns
        | M::Seto
        | M::Setp
        | M::Sets
        | M::Pcmpeqb
        | M::Pcmpeqw
        | M::Pcmpeqd
        | M::Pcmpeqq
        | M::Pcmpgtb
        | M::Pcmpgtw
        | M::Pcmpgtd
        | M::Pcmpgtq
        | M::Pminsb
        | M::Pminsw
        | M::Pminsd
        | M::Pminub
        | M::Pminuw
        | M::Pminud
        | M::Pmaxsb
        | M::Pmaxsw
        | M::Pmaxsd
        | M::Pmaxub
        | M::Pmaxuw
        | M::Pmaxud
        | M::Ptest
        | M::Phminposuw
        | M::Pcmpestri
        | M::Pcmpestrm
        | M::Pcmpistri
        | M::Pcmpistrm
        | M::Minss
        | M::Minsd
        | M::Minps
        | M::Minpd
        | M::Maxss
        | M::Maxsd
        | M::Maxps
        | M::Maxpd
        | M::Cmpss
        | M::Cmpsd
        | M::Cmpps
        | M::Cmppd
        | M::Comiss
        | M::Comisd
        | M::Ucomiss
        | M::Ucomisd
        | M::Vpcmpeqb
        | M::Vpcmpeqw
        | M::Vpcmpeqd
        | M::Vpcmpeqq
        | M::Vpcmpgtb
        | M::Vpcmpgtw
        | M::Vpcmpgtd
        | M::Vpcmpgtq
        | M::Vpcmpb
        | M::Vpcmpw
        | M::Vpcmpd
        | M::Vpcmpq
        | M::Vpcmpub
        | M::Vpcmpuw
        | M::Vpcmpud
        | M::Vpcmpuq
        | M::Vpminsb
        | M::Vpminsw
        | M::Vpminsd
        | M::Vpminsq
        | M::Vpminub
        | M::Vpminuw
        | M::Vpminud
        | M::Vpminuq
        | M::Vpmaxsb
        | M::Vpmaxsw
        | M::Vpmaxsd
        | M::Vpmaxsq
        | M::Vpmaxub
        | M::Vpmaxuw
        | M::Vpmaxud
        | M::Vpmaxuq
        | M::Vptest
        | M::Vtestps
        | M::Vtestpd
        | M::Vphminposuw
        | M::Vpcmpestri
        | M::Vpcmpestrm
        | M::Vpcmpistri
        | M::Vpcmpistrm
        | M::Vminss
        | M::Vminsd
        | M::Vminps
        | M::Vminpd
        | M::Vmaxss
        | M::Vmaxsd
        | M::Vmaxps
        | M::Vmaxpd
        | M::Vcmpss
        | M::Vcmpsd
        | M::Vcmpps
        | M::Vcmppd
        | M::Vcomiss
        | M::Vcomisd
        | M::Vucomiss
        | M::Vucomisd
        | M::Kortestw
        | M::Kortestb
        | M::Kortestd
        | M::Kortestq => Class::Compare,

        M::Shufps
        | M::Shufpd
        | M::Pshufb
        | M::Pshufd
        | M::Pshufhw
        | M::Pshuflw
        | M::Punpcklbw
        | M::Punpcklwd
        | M::Punpckldq
        | M::Punpcklqdq
        | M::Punpckhbw
        | M::Punpckhwd
        | M::Punpckhdq
        | M::Punpckhqdq
        | M::Unpcklps
        | M::Unpcklpd
        | M::Unpckhps
        | M::Unpckhpd
        | M::Packsswb
        | M::Packssdw
        | M::Packuswb
        | M::Packusdw
        | M::Pblendw
        | M::Pblendvb
        | M::Blendps
        | M::Blendpd
        | M::Blendvps
        | M::Blendvpd
        | M::Insertps
        | M::Extractps
        | M::Pinsrb
        | M::Pinsrw
        | M::Pinsrd
        | M::Pinsrq
        | M::Pextrb
        | M::Pextrw
        | M::Pextrd
        | M::Pextrq
        | M::Palignr
        | M::Pslldq
        | M::Psrldq
        | M::Movlhps
        | M::Movhlps
        | M::Movddup
        | M::Movshdup
        | M::Movsldup
        | M::Vshufps
        | M::Vshufpd
        | M::Vpshufb
        | M::Vpshufd
        | M::Vpshufhw
        | M::Vpshuflw
        | M::Vpunpcklbw
        | M::Vpunpcklwd
        | M::Vpunpckldq
        | M::Vpunpcklqdq
        | M::Vpunpckhbw
        | M::Vpunpckhwd
        | M::Vpunpckhdq
        | M::Vpunpckhqdq
        | M::Vunpcklps
        | M::Vunpcklpd
        | M::Vunpckhps
        | M::Vunpckhpd
        | M::Vpacksswb
        | M::Vpackssdw
        | M::Vpackuswb
        | M::Vpackusdw
        | M::Vpblendw
        | M::Vpblendd
        | M::Vpblendvb
        | M::Vblendps
        | M::Vblendpd
        | M::Vblendvps
        | M::Vblendvpd
        | M::Vinsertps
        | M::Vextractps
        | M::Vpinsrb
        | M::Vpinsrw
        | M::Vpinsrd
        | M::Vpinsrq
        | M::Vpextrb
        | M::Vpextrw
        | M::Vpextrd
        | M::Vpextrq
        | M::Vpalignr
        | M::Vpslldq
        | M::Vpsrldq
        | M::Vmovlhps
        | M::Vmovhlps
        | M::Vmovddup
        | M::Vmovshdup
        | M::Vmovsldup
        | M::Vpermd
        | M::Vpermq
        | M::Vpermps
        | M::Vpermpd
        | M::Vpermilps
        | M::Vpermilpd
        | M::Vperm2f128
        | M::Vperm2i128
        | M::Vpermb
        | M::Vpermw
        | M::Vpermi2d
        | M::Vpermi2q
        | M::Vpermi2ps
        | M::Vpermi2pd
        | M::Vpermt2b
        | M::Vpermt2w
        | M::Vpermt2d
        | M::Vpermt2q
        | M::Vpermt2ps
        | M::Vpermt2pd
        | M::Vinsertf128
        | M::Vinserti128
        | M::Vextractf128
        | M::Vextracti128
        | M::Vinsertf32x4
        | M::Vinsertf64x4
        | M::Vinserti32x4
        | M::Vinserti64x4
        | M::Vextractf32x4
        | M::Vextractf64x4
        | M::Vextracti32x4
        | M::Vextracti64x4
        | M::Valignd
        | M::Valignq
        | M::Vshufi32x4
        | M::Vshufi64x2
        | M::Vshuff32x4
        | M::Vshuff64x2
        | M::Vpblendmd
        | M::Vpblendmq
        | M::Vblendmps
        | M::Vblendmpd
        | M::Vpcompressd
        | M::Vpcompressq
        | M::Vcompressps
        | M::Vcompresspd
        | M::Vpexpandd
        | M::Vpexpandq
        | M::Vexpandps
        | M::Vexpandpd
        | M::Vpmovqd
        | M::Vpmovdw
        | M::Vpmovdb
        | M::Vpmovwb
        | M::Vpmovqw
        | M::Vpmovqb => Class::Shuffle,

        M::Nop
        | M::Pause
        | M::Endbr64
        | M::Vzeroupper
        | M::Vzeroall
        | M::Prefetchnta
        | M::Prefetcht0
        | M::Prefetcht1
        | M::Prefetcht2
        | M::Prefetchw => Class::Nothing,

        M::Hlt => Class::Control,

        _ => Class::Other,
    }
}

#[cfg(test)]
mod tests {
    use iced_x86::code_asm::*;
    use iced_x86::{Decoder, DecoderOptions, IcedError};

    use super::*;
    use crate::model::Step;

    fn decoded(bytes: &[u8]) -> Facts {
        facts(&Decoder::with_ip(64, bytes, 0x1000, DecoderOptions::NONE).decode(), &mut InstructionInfoFactory::new())
    }

    fn one(build: impl FnOnce(&mut CodeAssembler) -> Result<(), IcedError>) -> Facts {
        let mut assembler = CodeAssembler::new(64).unwrap();
        build(&mut assembler).unwrap();
        decoded(&assembler.assemble(0x1000).unwrap())
    }

    fn regs(numbers: &[u8]) -> RegSet {
        let mut set = RegSet::default();
        for &number in numbers {
            set.add(Reg(number));
        }
        set
    }

    fn vectors(numbers: &[u8]) -> VecSet {
        let mut set = VecSet::default();
        for &number in numbers {
            set.add(number);
        }
        set
    }

    fn used(facts: Facts) -> (VecSet, VecSet) {
        (facts.vectors_read, facts.vectors_written)
    }

    #[test]
    fn vector_registers() {
        assert_eq!(used(one(|a| a.addss(xmm0, xmm1))), (vectors(&[0, 1]), vectors(&[0])));
        assert_eq!(used(one(|a| a.vaddps(ymm2, ymm3, ymm4))), (vectors(&[3, 4]), vectors(&[2])));
        assert_eq!(used(one(|a| a.vpaddd(zmm31, zmm17, zmm1))), (vectors(&[1, 17]), vectors(&[31])));
        assert_eq!(used(one(|a| a.vcvtsi2ss(xmm0, xmm1, eax))), (vectors(&[1]), vectors(&[0])));
        assert_eq!(used(one(|a| a.vmovdqu(ymmword_ptr(rax), ymm9))), (vectors(&[9]), vectors(&[])));
        assert_eq!(used(one(|a| a.xorps(xmm1, xmm1))), (vectors(&[]), vectors(&[1])));
        assert_eq!(used(one(|a| a.vpxor(xmm0, xmm2, xmm2))), (vectors(&[]), vectors(&[0])));
        assert_eq!(used(one(|a| a.call(rax))), (vectors(&[]), vectors(&[0, 1, 2, 3, 4, 5])));
        assert_eq!(used(one(|a| a.add(rax, rcx))), (vectors(&[]), vectors(&[])));
    }

    #[test]
    fn steps_and_stack_pointer() {
        let add = one(|a| a.add(rax, 8));
        assert_eq!(add.step(), Some(Step { reg: Reg(0), by: 8 }));
        assert_eq!((add.reads, add.writes), (regs(&[0]), regs(&[0])));
        assert_eq!(one(|a| a.sub(ecx, -1)).step(), Some(Step { reg: Reg(1), by: 1 }));
        assert_eq!(one(|a| a.lea(eax, ptr(rax - 4))).step(), Some(Step { reg: Reg(0), by: -4 }));
        assert_eq!(one(|a| a.lea(eax, ptr(rcx + 4))).step(), None);
        assert_eq!(one(|a| a.inc(al)).step(), None);

        let sub = one(|a| a.sub(rsp, 40));
        assert_eq!((sub.step(), sub.sp_change), (None, -40));
        assert_eq!(one(|a| a.lea(rsp, ptr(rsp + 16))).sp_change, 16);
        assert_eq!(one(|a| a.and(rsp, -32)).sp_change, 0);
        let push = one(|a| a.push(rbx));
        assert_eq!((push.sp_change, push.mem), (-8, None));
        assert_eq!((push.reads, push.writes), (regs(&[3, 4]), regs(&[4])));
    }

    fn sets(to: u8, base: Option<u8>, index: Option<u8>, scale: i64, disp: i64) -> Option<Sum> {
        Some(Sum { to: Reg(to), base: base.map(Reg), index: index.map(Reg), scale, disp })
    }

    #[test]
    fn copies_and_constants() {
        assert_eq!(one(|a| a.mov(rax, rcx)).sets, sets(0, Some(1), None, 1, 0));
        assert_eq!(one(|a| a.mov(eax, ecx)).sets, sets(0, Some(1), None, 1, 0));
        assert_eq!(one(|a| a.movsxd(rax, ecx)).sets, sets(0, Some(1), None, 1, 0));
        assert_eq!(one(|a| a.mov(rbx, rsp)).sets, sets(3, Some(4), None, 1, 0));
        assert_eq!(one(|a| a.mov(rax, -1_i64)).sets, sets(0, None, None, 1, -1));
        assert_eq!(one(|a| a.mov(eax, -1)).sets, sets(0, None, None, 1, 0xffff_ffff));
        assert_eq!(one(|a| a.xor(eax, eax)).sets, sets(0, None, None, 1, 0));
        assert_eq!(one(|a| a.sub(rdx, rdx)).sets, sets(2, None, None, 1, 0));
    }

    #[test]
    fn sums_and_products() {
        assert_eq!(one(|a| a.add(rax, 8)).sets, sets(0, Some(0), None, 1, 8));
        assert_eq!(one(|a| a.sub(rax, 8)).sets, sets(0, Some(0), None, 1, -8));
        assert_eq!(one(|a| a.add(rax, rcx)).sets, sets(0, Some(0), Some(1), 1, 0));
        assert_eq!(one(|a| a.add(rax, rax)).sets, sets(0, Some(0), Some(0), 1, 0));
        assert_eq!(one(|a| a.sub(rax, rcx)).sets, sets(0, Some(0), Some(1), -1, 0));
        assert_eq!(one(|a| a.add(rax, rsp)).sets, sets(0, Some(0), Some(4), 1, 0));
        assert_eq!(one(|a| a.inc(rcx)).sets, sets(1, Some(1), None, 1, 1));
        assert_eq!(one(|a| a.dec(ecx)).sets, sets(1, Some(1), None, 1, -1));
        assert_eq!(one(|a| a.neg(rax)).sets, sets(0, None, Some(0), -1, 0));
        assert_eq!(one(|a| a.shl(rax, 3)).sets, sets(0, None, Some(0), 8, 0));
        assert_eq!(one(|a| a.shl(eax, 1)).sets, sets(0, None, Some(0), 2, 0));
        assert_eq!(one(|a| a.imul_3(rax, rcx, 12)).sets, sets(0, None, Some(1), 12, 0));
        assert_eq!(one(|a| a.imul_3(eax, ecx, -3)).sets, sets(0, None, Some(1), -3, 0));
    }

    #[test]
    fn addresses_as_sums() {
        assert_eq!(one(|a| a.lea(rax, ptr(rcx + rdx * 4 + 8))).sets, sets(0, Some(1), Some(2), 4, 8));
        assert_eq!(one(|a| a.lea(eax, ptr(rcx + rcx))).sets, sets(0, Some(1), Some(1), 1, 0));
        assert_eq!(one(|a| a.lea(rax, ptr(rcx * 8))).sets, sets(0, None, Some(1), 8, 0));
        assert_eq!(one(|a| a.lea(rax, ptr(rsp - 16))).sets, sets(0, Some(4), None, 1, -16));
        // lea rax, [rip + 0xff9], seven bytes long, at 0x1000.
        let relative = decoded(&[0x48, 0x8d, 0x05, 0xf9, 0x0f, 0x00, 0x00]);
        assert_eq!(relative.sets, sets(0, None, None, 1, 0x2000));
    }

    #[test]
    fn values_that_are_no_sum() {
        assert_eq!(one(|a| a.mov(ax, cx)).sets, None);
        assert_eq!(one(|a| a.add(al, 1)).sets, None);
        assert_eq!(one(|a| a.cmove(rax, rcx)).sets, None);
        assert_eq!(one(|a| a.mov(rax, qword_ptr(rcx))).sets, None);
        assert_eq!(one(|a| a.add(rax, qword_ptr(rcx))).sets, None);
        assert_eq!(one(|a| a.mov(qword_ptr(rax), rcx)).sets, None);
        assert_eq!(one(|a| a.shl(rax, cl)).sets, None);
        assert_eq!(one(|a| a.imul_2(rax, rcx)).sets, None);
        assert_eq!(one(|a| a.imul(rcx)).sets, None);
        assert_eq!(one(|a| a.sub(rsp, 40)).sets, None);
        assert_eq!(one(|a| a.mov(rsp, rbp)).sets, None);
    }

    #[test]
    fn stack_addresses() {
        let address = |base, offset| Some(FrameAddress { base, offset });
        assert_eq!(one(|a| a.lea(rax, ptr(rsp + 8))).frame_address, address(Reg::SP, Some(8)));
        assert_eq!(one(|a| a.lea(rax, ptr(rbp - 32))).frame_address, address(Reg::BP, Some(-32)));
        assert_eq!(one(|a| a.lea(rax, ptr(rsp + rcx * 4 + 8))).frame_address, address(Reg::SP, None));
        assert_eq!(one(|a| a.lea(rax, ptr(rcx + rbp))).frame_address, address(Reg::BP, None));
        assert_eq!(one(|a| a.mov(rbp, rsp)).frame_address, address(Reg::SP, Some(0)));
        assert_eq!(one(|a| a.mov(qword_ptr(rax), rsp)).frame_address, address(Reg::SP, Some(0)));
        assert_eq!(one(|a| a.lea(rax, ptr(rcx + 8))).frame_address, None);
        assert_eq!(one(|a| a.mov(rax, qword_ptr(rsp))).frame_address, None);
    }

    #[test]
    fn memory_operands() {
        let add = one(|a| a.add(dword_ptr(rdi + rcx * 4 - 8), eax));
        let (base, index) = (Some(Reg(7)), Some(Reg(1)));
        let expected = Mem { base, index, scale: 4, disp: -8, size: 4, read: true, write: true };
        assert_eq!(add.mem, Some(expected));
        assert_eq!(add.reads, regs(&[0, 1, 7]));

        // mov rax, [rip + 0xff9], seven bytes long, at 0x1000.
        let relative = decoded(&[0x48, 0x8b, 0x05, 0xf9, 0x0f, 0x00, 0x00]).mem.unwrap();
        assert_eq!((relative.base, relative.disp, relative.read, relative.write), (None, 0x2000, true, false));
        // mov rax, gs:[0x30]
        assert_eq!(decoded(&[0x65, 0x48, 0x8b, 0x04, 0x25, 0x30, 0x00, 0x00, 0x00]).mem, None);
        assert_eq!(one(|a| a.lea(rax, ptr(rcx + rdx))).mem, None);
        assert_eq!(one(|a| a.nop_1(dword_ptr(rax))).mem, None);
        assert!(one(|a| a.call(qword_ptr(rax))).mem.unwrap().read);
    }

    #[test]
    fn implicit_and_partial_registers() {
        let call = one(|a| a.call(rbx));
        assert_eq!(call.class, Class::Control);
        assert_eq!(call.writes, regs(&[0, 1, 2, 4, 8, 9, 10, 11]));
        assert_eq!((call.reads, call.sp_change), (regs(&[3, 4]), 0));

        let div = one(|a| a.div(rcx));
        assert_eq!((div.reads, div.writes), (regs(&[0, 1, 2]), regs(&[0, 2])));

        let clear = one(|a| a.xor(eax, eax));
        assert_eq!((clear.class, clear.reads, clear.writes), (Class::Move, regs(&[]), regs(&[0])));
        assert_eq!(one(|a| a.sub(rdx, rdx)).reads, regs(&[]));
        assert_eq!(one(|a| a.setne(al)).reads, regs(&[0]));

        let copy = one(|a| a.rep().movsb());
        assert_eq!((copy.class, copy.mem), (Class::Block, None));
        assert_eq!((copy.reads, copy.writes), (regs(&[1, 6, 7]), regs(&[1, 6, 7])));
    }

    #[test]
    fn packed_width() {
        assert_eq!(one(|a| a.vpaddd(ymm0, ymm1, ymm2)).packed, 32);
        assert_eq!(one(|a| a.paddd(xmm0, xmm1)).packed, 16);
        assert_eq!(one(|a| a.vmovdqu(ymmword_ptr(rax), ymm1)).packed, 32);
        assert_eq!(one(|a| a.vextracti128(xmm0, ymm1, 1)).packed, 32);
        assert_eq!(one(|a| a.addss(xmm0, xmm1)).packed, 0);
        assert_eq!(one(|a| a.vmovq(rax, xmm0)).packed, 0);
        assert_eq!(one(|a| a.vzeroupper()).class, Class::Nothing);
        let clear = one(|a| a.vpxor(ymm0, ymm1, ymm1));
        assert_eq!((clear.class, clear.packed), (Class::Move, 0));
        assert_eq!(one(|a| a.vpxor(ymm0, ymm1, ymm2)).packed, 32);
    }

    #[test]
    fn bytes_that_are_no_instruction() {
        let facts = decoded(&[0x06]);
        assert_eq!((facts.mem, facts.reads, facts.writes), (None, regs(&[]), regs(&[])));
    }
}
