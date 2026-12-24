//! The path that ran, from the registers before each instruction.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;

use crate::model::{Body, CheckKind, Flow, Function, Image, Mem};

/// The state of the thread before an instruction runs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Moment {
    /// An address of the image.
    pub address: u64,
    /// By the numbers of `Reg`.
    pub registers: [u64; 16],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Access {
    /// Of the instruction.
    pub at: u64,
    pub address: u64,
    pub size: u16,
    pub write: bool,
}

/// The loads and stores in the order they ran. An instruction that reads and writes gives two, the read first.
/// Moments outside the function are skipped. Only what `Facts::mem` holds is there: the stack accesses of a push, a
/// pop, a call and a return, gathers, string instructions and gs or fs addresses are left out.
#[must_use]
pub fn accesses(body: &Body, moments: &[Moment]) -> Vec<Access> {
    let insns = &body.cfg.insns;
    let mut out = Vec::new();
    for moment in moments {
        let found = insns.binary_search_by_key(&moment.address, |i| i.address).ok().and_then(|at| insns.get(at));
        let Some(mem) = found.and_then(|insn| insn.facts.mem) else {
            continue;
        };
        let access = Access { at: moment.address, address: effective(mem, moment), size: mem.size, write: false };
        if mem.read {
            out.push(access);
        }
        if mem.write {
            out.push(Access { write: true, ..access });
        }
    }
    out
}

fn effective(mem: Mem, moment: &Moment) -> u64 {
    let value = |reg: Option<crate::model::Reg>| {
        reg.and_then(|reg| moment.registers.get(usize::from(reg.0))).copied().unwrap_or(0)
    };
    let index = value(mem.index).wrapping_mul(u64::from(mem.scale));
    mem.disp.cast_unsigned().wrapping_add(value(mem.base)).wrapping_add(index)
}

#[derive(Default)]
struct Branch {
    taken: u64,
    not_taken: u64,
    changed: u64,
    last: Option<bool>,
}

#[derive(Default)]
struct Guard {
    ran: u64,
    failed: u64,
}

/// How often each loop was entered and turned, and which way each branch went, as text.
#[must_use]
pub fn text(_image: &Image, function: &Function, body: &Body, moments: &[Moment]) -> String {
    let insns = &body.cfg.insns;
    let blocks = &body.cfg.blocks;
    let index_of = |address: u64| insns.binary_search_by_key(&address, |i| i.address).ok();

    let mut block_of = vec![usize::MAX; insns.len()];
    for (number, block) in blocks.iter().enumerate() {
        if let Some(slots) = block_of.get_mut(block.first..block.end) {
            slots.fill(number);
        }
    }
    // The loops around each block, in rising order.
    let mut loops_of: Vec<Vec<usize>> = vec![Vec::new(); blocks.len()];
    for (number, found) in body.loops.iter().enumerate() {
        for &block in &found.blocks {
            if let Some(list) = loops_of.get_mut(block) {
                list.push(number);
            }
        }
    }
    let around = |block: usize| loops_of.get(block).map_or(&[][..], Vec::as_slice);
    let checks: HashMap<u64, CheckKind> = body
        .shapes
        .iter()
        .chain([&body.outside])
        .flat_map(|shape| &shape.checks)
        .map(|check| (check.address, check.kind))
        .collect();

    // For each loop, the turns of each time it was entered.
    let mut turns: Vec<Vec<u64>> = vec![Vec::new(); body.loops.len()];
    let mut inside = vec![false; body.loops.len()];
    let mut current = usize::MAX;
    let mut branches: BTreeMap<u64, Branch> = BTreeMap::new();
    let mut guards: BTreeMap<u64, (CheckKind, Guard)> = BTreeMap::new();

    for (step, moment) in moments.iter().enumerate() {
        let Some(at) = index_of(moment.address) else {
            continue;
        };
        let (Some(insn), Some(&block)) = (insns.get(at), block_of.get(at)) else {
            continue;
        };
        if block != current {
            for &number in around(current) {
                if around(block).binary_search(&number).is_err()
                    && let Some(flag) = inside.get_mut(number)
                {
                    *flag = false;
                }
            }
            for &number in around(block) {
                if let (Some(flag), Some(list)) = (inside.get_mut(number), turns.get_mut(number))
                    && !*flag
                {
                    *flag = true;
                    list.push(0);
                }
            }
            current = block;
        }
        if blocks.get(block).is_some_and(|b| b.first == at) {
            for &number in around(block) {
                if body.loops.get(number).is_some_and(|l| l.header == block)
                    && let Some(count) = turns.get_mut(number).and_then(|list| list.last_mut())
                {
                    *count += 1;
                }
            }
        }

        let (Flow::Branch(target) | Flow::TailBranch(target)) = insn.flow else {
            continue;
        };
        let Some(next) = step.checked_add(1).and_then(|n| moments.get(n)) else {
            continue;
        };
        let fall = insn.address.wrapping_add(u64::from(insn.len));
        if let Some(&kind) = checks.get(&insn.address) {
            // Either way of the branch can be the one that never returns.
            let never = index_of(next.address)
                .and_then(|n| block_of.get(n))
                .and_then(|&b| blocks.get(b))
                .map(|b| b.never_returns);
            let failed = never.unwrap_or(matches!(insn.flow, Flow::TailBranch(_)) && next.address != fall);
            let guard = &mut guards.entry(insn.address).or_insert_with(|| (kind, Guard::default())).1;
            guard.ran += 1;
            guard.failed += u64::from(failed);
            continue;
        }
        let taken = if next.address == fall {
            false
        } else if next.address == target || matches!(insn.flow, Flow::TailBranch(_)) {
            true
        } else {
            continue;
        };
        let branch = branches.entry(insn.address).or_default();
        if taken {
            branch.taken += 1;
        } else {
            branch.not_taken += 1;
        }
        branch.changed += u64::from(branch.last.is_some_and(|last| last != taken));
        branch.last = Some(taken);
    }

    let offset = |address: u64| address.wrapping_sub(function.address);
    let mut out = String::new();
    for (number, (found, mut list)) in body.loops.iter().zip(turns).enumerate() {
        let start = body.cfg.insns_of(found.header).first().map_or(0, |i| offset(i.address));
        let _ = write!(out, "L{} +{start:#x}: ", number + 1);
        list.sort_unstable();
        let (Some(&min), Some(&median), Some(&max)) =
            (list.first(), list.get(list.len().saturating_sub(1) / 2), list.last())
        else {
            out.push_str("not entered\n");
            continue;
        };
        let _ = write!(out, "entered {}, ", times(list.len() as u64));
        let _ = if min != max {
            writeln!(out, "turns min {min}, median {median}, max {max}")
        } else {
            let each = if list.len() > 1 { " each" } else { "" };
            writeln!(out, "{min} turn{}{each}", if min == 1 { "" } else { "s" })
        };
    }
    for (address, branch) in branches {
        let _ = writeln!(
            out,
            "branch +{:#x}: taken {}, not taken {}, changed {}",
            offset(address),
            branch.taken,
            branch.not_taken,
            times(branch.changed)
        );
    }
    for (address, (kind, guard)) in guards {
        if guard.failed > 0 {
            let _ = writeln!(
                out,
                "check +{:#x} ({}): failed {} of {}",
                offset(address),
                kind_name(kind),
                guard.failed,
                times(guard.ran)
            );
        }
    }
    out
}

fn times(count: u64) -> String {
    format!("{count} time{}", if count == 1 { "" } else { "s" })
}

fn kind_name(kind: CheckKind) -> &'static str {
    match kind {
        CheckKind::Bounds => "bounds",
        CheckKind::Slice => "slice range",
        CheckKind::Unwrap => "unwrap",
        CheckKind::Arithmetic => "arithmetic",
        CheckKind::Allocation => "allocation",
        CheckKind::Other => "other",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Check, Class, Facts, Insn, Reg, RegSet, Shape, VecSet};

    fn insn(address: u64, len: u8, flow: Flow, mem: Option<Mem>) -> Insn {
        let facts = Facts {
            class: Class::Other,
            packed: 0,
            mem,
            reads: RegSet::default(),
            writes: RegSet::default(),
            vectors_read: VecSet::default(),
            vectors_written: VecSet::default(),
            sets: None,
            frame_address: None,
            sp_change: 0,
            kind: 0,
        };
        Insn { address, len, flow, facts }
    }

    fn body(insns: Vec<Insn>) -> Body {
        let cfg = crate::cfg::build(0x100, insns);
        let loops = crate::loops::find(&cfg);
        let shapes = vec![Shape::default(); loops.len()];
        Body { cfg, loops, shapes, outside: Shape::default() }
    }

    fn run(addresses: &[u64]) -> Vec<Moment> {
        addresses.iter().map(|&address| Moment { address, registers: [0; 16] }).collect()
    }

    fn function() -> Function {
        Function { address: 0x100, size: 0x20, name: None }
    }

    fn report(body: &Body, addresses: &[u64]) -> String {
        text(&Image::default(), &function(), body, &run(addresses))
    }

    fn counting() -> Body {
        body(vec![
            insn(0x100, 4, Flow::Next, None),
            insn(0x104, 4, Flow::Next, None),
            insn(0x108, 2, Flow::Branch(0x100), None),
            insn(0x10a, 1, Flow::Return, None),
        ])
    }

    #[test]
    fn addresses_from_registers() {
        let mem = |base, index, disp, read, write| Some(Mem { base, index, scale: 4, disp, size: 4, read, write });
        let body = body(vec![
            insn(0x100, 4, Flow::Next, mem(Some(Reg(6)), Some(Reg(1)), -8, true, true)),
            insn(0x104, 4, Flow::Next, mem(None, None, 0x2000, true, false)),
            insn(0x108, 1, Flow::Return, None),
        ]);
        let mut moments = run(&[0x100, 0x104, 0x108, 0x9999, 0x102]);
        if let Some(first) = moments.first_mut() {
            first.registers[6] = 0x1000;
            first.registers[1] = u64::MAX;
        }
        let read = Access { at: 0x100, address: 0xff4, size: 4, write: false };
        let fixed = Access { at: 0x104, address: 0x2000, size: 4, write: false };
        assert_eq!(accesses(&body, &moments), [read, Access { write: true, ..read }, fixed]);
    }

    #[test]
    fn loop_and_branch() {
        let trace = [0x100, 0x104, 0x108, 0x100, 0x104, 0x108, 0x100, 0x104, 0x108, 0x10a];
        assert_eq!(
            report(&counting(), &trace),
            "L1 +0x0: entered 1 time, 3 turns\nbranch +0x8: taken 2, not taken 1, changed 1 time\n"
        );
    }

    #[test]
    fn entries_that_differ() {
        let trace = [0x100, 0x104, 0x108, 0x10a, 0x100, 0x104, 0x108, 0x100, 0x104, 0x108, 0x10a];
        let out = report(&counting(), &trace);
        assert_eq!(out.lines().next(), Some("L1 +0x0: entered 2 times, turns min 1, median 1, max 2"));
    }

    #[test]
    fn nothing_ran() {
        assert_eq!(report(&counting(), &[0x9999]), "L1 +0x0: not entered\n");
        assert_eq!(report(&Body::default(), &[0x100]), "");
    }

    #[test]
    fn a_check_is_said_only_when_it_failed() {
        let mut body = body(vec![
            insn(0x100, 4, Flow::Next, None),
            insn(0x104, 2, Flow::Branch(0x10a), None),
            insn(0x106, 4, Flow::Return, None),
            insn(0x10a, 5, Flow::LastCall(None), None),
        ]);
        body.outside.checks.push(Check { address: 0x104, kind: CheckKind::Bounds, name: None });
        assert_eq!(report(&body, &[0x100, 0x104, 0x106]), "");
        assert_eq!(report(&body, &[0x100, 0x104, 0x10a]), "check +0x4 (bounds): failed 1 of 1 time\n");
    }
}
