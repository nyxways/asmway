//! Machine IR of x86-64.

use std::collections::{BTreeMap, BTreeSet};

use super::Measure;

const HEADER: &str = "# Machine code for function ";
const FOOTER: &str = "# End machine code";

pub(super) fn is_machine(text: &str) -> bool {
    text.lines().any(|line| line.starts_with(HEADER))
}

pub(super) fn measure(text: &str) -> Measure {
    let lines = || text.lines().take_while(|line| !line.starts_with(FOOTER));
    // Spill slots are made by the register allocator, so a function still in SSA form has none.
    let in_ssa = lines()
        .find_map(|line| line.strip_prefix(HEADER))
        .and_then(|header| header.split_once(": "))
        .is_some_and(|(_, properties)| properties.split(", ").any(|p| p.trim() == "IsSSA"));
    // A slot whose address is taken is an object of the function.
    let addressed: BTreeSet<u32> =
        lines().filter(|line| opcode_of(line).is_some_and(|(op, _)| op.starts_with("LEA"))).flat_map(slots).collect();

    let mut measure = Measure::default();
    // For each block its number and the numbers of its successors.
    let mut blocks: Vec<(u32, BTreeSet<u32>)> = Vec::new();
    for line in lines() {
        if let Some(number) = line.strip_prefix("bb.").and_then(leading_number) {
            blocks.push((number, BTreeSet::new()));
            continue;
        }
        let Some((_, successors)) = blocks.last_mut() else { continue };
        if !line.starts_with(' ') {
            continue;
        }
        if let Some(list) = line.trim_start().strip_prefix("successors:") {
            // The probabilities after ';' name the same blocks again.
            let list = list.split(';').next().unwrap_or_default();
            successors.extend(list.split("%bb.").skip(1).filter_map(leading_number));
            continue;
        }
        if !line.trim_start().starts_with([';', '}']) && !line.trim_start().starts_with("liveins:") {
            instruction(line, in_ssa, &addressed, &mut measure);
        }
    }
    measure.blocks = count(blocks.len());
    measure.loops = back_edges(&blocks);
    measure
}

fn instruction(line: &str, in_ssa: bool, addressed: &BTreeSet<u32>, measure: &mut Measure) {
    let (code, memory) = line.split_once(" :: ").unwrap_or((line, ""));
    let Some((op, operands)) = opcode_of(code) else { return };
    // These leave no machine instruction behind. A bundle's members are on lines of their own.
    let pseudo = matches!(
        op,
        "PHI" | "IMPLICIT_DEF" | "KILL" | "BUNDLE" | "CFI_INSTRUCTION" | "SUBREG_TO_REG" | "EH_LABEL" | "GC_LABEL"
    ) || ["DBG_", "SEH_", "LIFETIME_", "ADJCALLSTACK", "ANNOTATION_", "PSEUDO_PROBE", "MEMBARRIER"]
        .iter()
        .any(|prefix| op.starts_with(prefix));
    if pseudo {
        return;
    }
    add(&mut measure.instructions);

    let call = ["CALL", "TAILJMP", "TCRETURN"].iter().any(|prefix| op.starts_with(prefix));
    if call {
        // A call through a register or memory that names no symbol has no name to be counted under.
        if let Some(name) = symbol(operands) {
            add(measure.calls.entry(name.to_owned()).or_default());
        }
    }
    if op.contains("DIV") {
        add(&mut measure.divisions);
    }
    // Calls, returns, and the saving and restoring of registers name vector registers without computing on them.
    let moves_registers =
        code.contains("frame-setup ") || code.contains("frame-destroy ") || memory.contains("%fixed-stack.");
    if !call && !op.starts_with("RET") && !moves_registers {
        measure.vector = measure.vector.max(width(op, operands));
    }
    accesses(memory, in_ssa, addressed, measure);
}

/// The first word that starts with a capital: registers start with a sigil, and their flags are lower case.
fn opcode_of(line: &str) -> Option<(&str, &str)> {
    let mut rest = line;
    loop {
        rest = rest.trim_start();
        if rest.is_empty() {
            return None;
        }
        let (word, after) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
        if word.starts_with(|c: char| c.is_ascii_uppercase()) {
            return Some((word, after));
        }
        rest = after;
    }
}

/// Bytes that the instruction works on as a vector, 0 for none.
fn width(op: &str, operands: &str) -> u32 {
    let name = op.strip_prefix('V').unwrap_or(op);
    // Names that start with P are packed integer operations, `PMINSD` and `PACKSSDW` among them.
    let scalar_name = !name.starts_with('P')
        && !["BROADCAST", "COMPRESS", "CLASS"].iter().any(|part| name.contains(part))
        && (name.contains("SS")
            || name.contains("SD")
            || (name.contains("MOV") && (name.contains("PDI") || name.contains("PQI"))));
    if scalar_name {
        return 0;
    }
    // The letter of the register size stands before the operand kinds: `VADDPSYrr`, `VPADDDZ256rm`.
    let sized = |letter: char| {
        // The Y of `COPY` is no size.
        op != "COPY"
            && op.match_indices(letter).any(|(at, _)| {
                op.get(at.saturating_add(1)..)
                    .is_some_and(|after| after.is_empty() || after.starts_with(['r', 'm', 'k', 'b', '_']))
            })
    };
    let has = |parts: [&str; 2]| parts.iter().any(|part| operands.contains(part));
    if op.contains("Z128") {
        16
    } else if op.contains("Z256") {
        32
    } else if sized('Z') || has([":vr512", "$zmm"]) {
        64
    } else if sized('Y') || has([":vr256", "$ymm"]) {
        32
    } else if operands.contains(":vr128") || (op != "COPY" && operands.contains("$xmm")) {
        // A copy of an xmm register can be a scalar float on its way.
        16
    } else {
        0
    }
}

fn symbol(operands: &str) -> Option<&str> {
    let at = operands.find(['@', '&'])?;
    let name = operands.get(at.checked_add(1)?..)?;
    let name = match name.strip_prefix('"') {
        Some(quoted) => quoted.split('"').next(),
        None => name.split([',', ' ']).next(),
    };
    name.filter(|name| !name.is_empty())
}

/// The numbers of the stack slots without a name in `text`. A named slot, `%stack.0.buf`, is a variable of the
/// function.
fn slots(text: &str) -> impl Iterator<Item = u32> + '_ {
    text.split("%stack.").skip(1).filter_map(|after| {
        let digits = after.len() - after.trim_start_matches(|c: char| c.is_ascii_digit()).len();
        let named = after.get(digits..).is_some_and(|rest| rest.starts_with('.'));
        if named { None } else { leading_number(after) }
    })
}

/// Counts what stands after `::`, one group in parentheses for each access.
///
/// A spill is told from an access to an object of the function by what the access names: the register allocator has
/// only the slot (`into %stack.3`), while an object of the source comes with its IR value (`into %ir.3`) or has a
/// name. Temporaries that instruction selection makes look like spills only if their address is never taken.
fn accesses(memory: &str, in_ssa: bool, addressed: &BTreeSet<u32>, measure: &mut Measure) {
    let mut depth = 0_u32;
    let mut start = 0;
    for (at, c) in memory.char_indices() {
        if c == '(' {
            if depth == 0 {
                start = at;
            }
            depth = depth.saturating_add(1);
        } else if c == ')' && depth > 0 {
            depth -= 1;
            if depth > 0 {
                continue;
            }
            let Some(group) = memory.get(start..at) else { continue };
            // `volatile load`, `load store seq_cst`: the kind is among the words before the type.
            let kind = group.get(1..).and_then(|g| g.split('(').next()).unwrap_or_default();
            let load = kind.split_whitespace().any(|word| word == "load");
            let store = kind.split_whitespace().any(|word| word == "store");
            if !in_ssa && slots(group).any(|slot| !addressed.contains(&slot)) {
                if load {
                    add(&mut measure.spills);
                }
                if store {
                    add(&mut measure.spills);
                }
            } else {
                if load {
                    add(&mut measure.loads);
                }
                if store {
                    add(&mut measure.stores);
                }
            }
        }
    }
}

/// Edges that go back to a block on the path of a depth-first walk.
fn back_edges(blocks: &[(u32, BTreeSet<u32>)]) -> u32 {
    let successors: BTreeMap<u32, &BTreeSet<u32>> = blocks.iter().map(|(number, next)| (*number, next)).collect();
    let edges = |block: u32| successors.get(&block).map(|next| next.iter()).unwrap_or_default();
    let mut seen = BTreeSet::new();
    let mut on_path = BTreeSet::new();
    let mut found = 0;
    for &(root, _) in blocks {
        if !seen.insert(root) {
            continue;
        }
        on_path.insert(root);
        let mut path = vec![(root, edges(root))];
        while let Some((block, rest)) = path.last_mut() {
            let block = *block;
            let Some(&next) = rest.next() else {
                on_path.remove(&block);
                path.pop();
                continue;
            };
            if on_path.contains(&next) {
                add(&mut found);
            } else if successors.contains_key(&next) && seen.insert(next) {
                on_path.insert(next);
                path.push((next, edges(next)));
            }
        }
    }
    found
}

fn leading_number(text: &str) -> Option<u32> {
    text.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok()
}

fn add(to: &mut u32) {
    *to = to.saturating_add(1);
}

fn count(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn function(properties: &str, body: &str) -> String {
        format!("# Machine code for function kernel: {properties}\n{body}\n# End machine code for function kernel.\n")
    }

    const ALLOCATED: &str = "NoPHIs, TracksLiveness, NoVRegs";

    #[test]
    fn header_tells_machine_code() {
        assert!(is_machine("*** IR Dump After x ***\n# Machine code for function kernel: IsSSA\n"));
        assert!(!is_machine("define void @kernel() {\n  ret void\n}\n"));
        assert!(!is_machine(""));
    }

    #[test]
    fn counts_blocks_loops_and_instructions_but_no_phi_or_debug() {
        let text = function(
            "IsSSA, TracksLiveness",
            "Frame Objects:
  fi#0: size=8, align=8, at location [SP+8]
Function Live Ins: $rcx in %67

bb.0 (%ir-block.3):
  successors: %bb.2(0x30000000), %bb.1(0x50000000); %bb.2(37.50%), %bb.1(62.50%)
  liveins: $rcx
  %67:gr64 = COPY $rcx
  JCC_1 %bb.2, 4, implicit $eflags

bb.1 (%ir-block.38):
; predecessors: %bb.0, %bb.1
  successors: %bb.2(0x04000000), %bb.1(0x7c000000); %bb.2(3.12%), %bb.1(96.88%)

  %17:gr64 = PHI %70:gr64, %bb.0, %50:gr64, %bb.1
  DBG_VALUE %17:gr64, $noreg
  CFI_INSTRUCTION def_cfa_offset 16
  %5:gr64 = IMPLICIT_DEF
  %73:gr64 = MOV64rm %67:gr64, 1, %17:gr64, 0, $noreg :: (load (s64) from %ir.57)
  JCC_1 %bb.1, 5, implicit $eflags

bb.2:
; predecessors: %bb.0, %bb.1
  MOV64mr %69:gr64, 1, $noreg, 0, $noreg, %66:gr64 :: (store (s64) into %ir.2)
  RET 0",
        );
        let m = measure(&text);
        assert_eq!((m.blocks, m.loops, m.instructions), (3, 1, 6));
        assert_eq!((m.loads, m.stores, m.spills, m.vector, m.divisions), (1, 1, 0, 0, 0));
        assert!(m.calls.is_empty());
    }

    #[test]
    fn tells_spills_from_objects_of_the_function() {
        let text = function(
            ALLOCATED,
            "bb.0:
  MOV64mr %stack.5, 1, $noreg, 0, $noreg, $rcx :: (store (s64) into %stack.5)
  CMP64mr %stack.3, 1, $noreg, 0, $noreg, $rax, implicit-def $eflags :: (load (s64) from %stack.3)
  VMOVUPSYmr %stack.0, 1, $noreg, 0, $noreg, killed renamable $ymm0 :: (store (s256) into %ir.3, align 16)
  renamable $rax = LEA64r %stack.1, 1, $noreg, 0, $noreg
  $rdx = MOV64rm %stack.1, 1, $noreg, 0, $noreg :: (load (s64) from %stack.1)
  $rdx = MOV64rm %stack.2.buf, 1, $noreg, 0, $noreg :: (load (s64) from %stack.2.buf)
  ADD32mi %stack.6, 1, $noreg, 0, $noreg, 1 :: (store (s32) into %stack.6), (load (s32) from %stack.6)",
        );
        let m = measure(&text);
        assert_eq!((m.spills, m.loads, m.stores, m.vector), (4, 2, 1, 32));
    }

    #[test]
    fn names_what_is_called() {
        let text = function(
            ALLOCATED,
            "bb.0:
  ADJCALLSTACKDOWN64 32, 0, 0, implicit-def dead $rsp
  CALL64pcrel32 @__rust_alloc, <regmask $rbx $xmm6 $xmm7>, implicit $rsp, implicit-def $rax
  CALL64pcrel32 &memcpy, <regmask $rbx>, implicit $rsp
  CALL64m $rip, 1, $noreg, target-flags(x86-gotpcrel) @__rust_alloc, $noreg :: (load (s64) from got)
  CALL64r renamable $rax, <regmask $rbx>
  TAILJMPd64 @\"odd name\", implicit $rsp, implicit $xmm0",
        );
        let m = measure(&text);
        let calls: Vec<(&str, u32)> = m.calls.iter().map(|(name, n)| (name.as_str(), *n)).collect();
        assert_eq!(calls, [("__rust_alloc", 2), ("memcpy", 1), ("odd name", 1)]);
        assert_eq!((m.instructions, m.loads, m.vector), (5, 1, 0));
    }

    #[test]
    fn vector_width_and_divisions() {
        for (line, expected) in [
            ("  %1:fr32 = VADDSSrm %0:fr32, %2:gr64, 1, $noreg, 0, $noreg", 0),
            ("  $xmm0 = ADDSSrr $xmm0(tied-def 0), $xmm1", 0),
            ("  %1:vr128 = VMOVDI2PDIrr %0:gr32", 0),
            ("  %1:fr32 = COPY $xmm0", 0),
            ("  $xmm0 = ADDPSrr $xmm0(tied-def 0), $xmm1", 16),
            ("  %1:vr128 = PMINSDrr %0:vr128, %2:vr128", 16),
            ("  %1:vr256 = VPBROADCASTDYrm $rip, 1, $noreg, %const.0, $noreg", 32),
            ("  %1:vr128 = VEXTRACTI128rri %0:vr256, 1", 32),
            ("  VMOVUPSYmr %0:gr64, 1, $noreg, 0, $noreg, %1:vr256", 32),
            ("  %1:vr128x = VPADDDZ128rr %0, %2", 16),
            ("  %1:vr512 = VADDPSZrr %0, %2", 64),
            ("  frame-setup VMOVAPSmr $rsp, 1, $noreg, 0, $noreg, killed $xmm6", 0),
        ] {
            assert_eq!(measure(&function(ALLOCATED, &format!("bb.0:\n{line}"))).vector, expected, "{line}");
        }
        let text = function(
            ALLOCATED,
            "bb.0:
  DIV32r $ecx, implicit-def $eax, implicit $eax
  IDIV64r $rcx, implicit-def $rax
  $xmm0 = VDIVSSrr $xmm0, $xmm1",
        );
        assert_eq!(measure(&text).divisions, 3);
    }

    #[test]
    fn counts_the_members_of_a_bundle() {
        let body = "bb.0:
  BUNDLE implicit-def $eflags {
    TEST64rr $rax, $rax, implicit-def $eflags
    JCC_1 %bb.0, 4, implicit $eflags
  }";
        let m = measure(&function(ALLOCATED, body));
        assert_eq!(m.instructions, 2);
    }

    #[test]
    fn damaged_text() {
        let text = function(
            "",
            "bb.x:
bb.99999999999:
bb.0:
  successors: %bb.7, %bb., %bb.0, %bb.0
  MOV64rm :: (load (s64) from %stack.
  MOV64rm :: )))((( load
  CALL64pcrel32 @",
        );
        let m = measure(&text);
        assert_eq!((m.blocks, m.loops, m.instructions), (1, 1, 3));
        assert!(m.calls.is_empty());
        assert_eq!(measure(""), Measure::default());
    }
}
