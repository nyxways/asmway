//! What a function returns, and what its callers do with it.

use std::collections::BTreeSet;

use crate::model::{Arch, Cfg, Class, Facts, Flow, Function, Image, Insn, Reg};
use crate::{isa, stack};

/// What a caller does with a result, the most of all paths after the call.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Fate {
    #[default]
    Dropped,
    /// It is there when the caller returns, so it may be the caller's own result.
    Passed,
    Used,
}

/// Results are numbers and pointers, or floats. By that, in this order.
pub(super) type ByKind<T> = [T; 2];

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Results {
    /// An instruction that makes the result, and whose work is for nothing else.
    pub made: ByKind<Option<u64>>,
    /// There is a way through the function that puts nothing where a number is returned.
    pub nothing: bool,
    /// The functions that are called.
    pub calls: Vec<(u64, ByKind<Fate>)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Holder {
    General(Reg),
    Vector(u8),
    Slot(Slot),
}

/// Bytes of the stack frame that no other code can get to, less the stack pointer at the entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Slot {
    start: i64,
    end: i64,
}

/// Where a result is, by kind: rax, xmm0, x0, v0.
const RETURNED: ByKind<Holder> = [Holder::General(Reg(0)), Holder::Vector(0)];

pub(super) struct Walk<'a> {
    image: &'a Image,
    function: &'a Function,
    cfg: &'a Cfg,
    /// For each instruction, what it uses of the stack frame.
    slots: Vec<Option<Slot>>,
}

impl<'a> Walk<'a> {
    pub(super) fn new(image: &'a Image, function: &'a Function, cfg: &'a Cfg) -> Self {
        let open = stack::open(cfg);
        let slot = |(insn, frame): (&Insn, [Option<i64>; 2])| {
            let mem = insn.facts.mem.filter(|mem| mem.index.is_none())?;
            let [sp, bp] = frame;
            let base = match mem.base? {
                Reg::SP => sp?,
                Reg::BP => bp?,
                _ => return None,
            };
            let start = base.checked_add(mem.disp)?;
            let end = start.checked_add(mem.size.into())?;
            (end <= open).then_some(Slot { start, end })
        };
        Self { image, function, cfg, slots: cfg.insns.iter().zip(stack::frames(cfg)).map(slot).collect() }
    }

    fn slot(&self, at: usize) -> Option<Slot> {
        *self.slots.get(at)?
    }

    fn uses_slot(&self, at: usize, slot: Slot) -> bool {
        self.slot(at).is_some_and(|own| own.start < slot.end && slot.start < own.end)
    }

    fn is_read(&self, holder: Holder, at: usize, facts: &Facts) -> bool {
        match holder {
            Holder::General(reg) => facts.reads.has(reg),
            Holder::Vector(number) => facts.vectors_read.has(number),
            Holder::Slot(slot) => facts.mem.is_some_and(|mem| mem.read) && self.uses_slot(at, slot),
        }
    }

    fn is_written(&self, holder: Holder, at: usize, facts: &Facts) -> bool {
        match holder {
            Holder::General(reg) => facts.writes.has(reg),
            Holder::Vector(number) => facts.vectors_written.has(number),
            Holder::Slot(slot) => facts.mem.is_some_and(|mem| mem.write) && self.uses_slot(at, slot),
        }
    }

    /// Where the instruction has the value from that it puts in the holder, when it does nothing else.
    fn copied(&self, at: usize, insn: &Insn, holder: Holder) -> Option<Holder> {
        let facts = &insn.facts;
        if let Some(from) = copied(insn) {
            return Some(Holder::General(from));
        }
        let mem = facts.mem.filter(|mem| facts.class == Class::Move && mem.read != mem.write)?;
        let own = self.slot(at)?;
        if mem.read {
            // A conditional move can leave the old value.
            return (!self.is_read(holder, at, facts)).then_some(Holder::Slot(own));
        }
        // Through the slot, whole.
        if holder != Holder::Slot(own) {
            return None;
        }
        let general = facts.reads.0 & !(1 << Reg::SP.0) & !mem.base.map_or(0, |base| 1 << base.0);
        match (general.count_ones(), facts.vectors_read.0.count_ones()) {
            (1, 0) => Some(Holder::General(Reg(u8::try_from(general.trailing_zeros()).ok()?))),
            (0, 1) => Some(Holder::Vector(u8::try_from(facts.vectors_read.0.trailing_zeros()).ok()?)),
            _ => None,
        }
    }

    /// Whether another instruction than those reads the slot.
    fn slot_is_read(&self, slot: Slot, but: &[usize]) -> bool {
        let mut insns = self.cfg.insns.iter().enumerate().filter(|(at, _)| !but.contains(at));
        insns.any(|(at, insn)| self.is_read(Holder::Slot(slot), at, &insn.facts))
    }

    pub(super) fn results(&self) -> Results {
        let mut results = Results::default();
        for (at, insn) in self.cfg.insns.iter().enumerate() {
            match insn.flow {
                Flow::Call(Some(target)) => results.calls.push((target, [0, 1].map(|kind| self.fate(at, kind)))),
                Flow::LastCall(Some(target)) => results.calls.push((target, [Fate::Dropped; 2])),
                Flow::TailCall(Some(target)) | Flow::TailBranch(target) => {
                    results.calls.push((target, [Fate::Passed; 2]));
                }
                _ => {}
            }
        }
        for (made, returned) in results.made.iter_mut().zip(RETURNED) {
            *made = self.made(returned, &mut results.nothing);
        }
        if results.nothing {
            results.made[0] = None;
        }
        results
    }

    /// Goes along every path after the instruction, each as far as `look` says.
    fn after(&self, at: usize, mut look: impl FnMut(usize, &Insn) -> bool) {
        let Some(own) = self.cfg.blocks.iter().find(|block| (block.first..block.end).contains(&at)) else { return };
        let mut goes_on =
            |from: usize, end: usize| (from..end).all(|at| self.cfg.insns.get(at).is_some_and(|insn| look(at, insn)));
        let mut seen = BTreeSet::new();
        let mut work = if goes_on(at + 1, own.end) { own.next.clone() } else { Vec::new() };
        while let Some(block) = work.pop() {
            let Some(b) = self.cfg.blocks.get(block).filter(|_| seen.insert(block)) else { continue };
            if goes_on(b.first, b.end) {
                work.extend(&b.next);
            }
        }
    }

    /// Whether a function that is called can take the value: calls do not say what they read.
    fn is_argument(&self, holder: Holder) -> bool {
        match holder {
            Holder::Slot(_) => false,
            Holder::Vector(_) => true,
            Holder::General(Reg(0)) => self.image.arch != Arch::X86_64,
            Holder::General(Reg(1 | 2 | 6..=9)) => true,
            Holder::General(Reg(reg)) => self.image.arch != Arch::X86_64 && reg < 8,
        }
    }

    fn fate(&self, call: usize, kind: usize) -> Fate {
        let mut fate = Fate::Dropped;
        let Some(&returned) = RETURNED.get(kind) else { return fate };
        self.after(call, |at, insn| {
            let is_call =
                matches!(insn.flow, Flow::Call(_) | Flow::LastCall(_) | Flow::TailCall(_) | Flow::TailBranch(_));
            // Builds without optimization keep it in a slot, also when nothing reads that.
            let kept = self.slot(at).filter(|_| insn.facts.class == Class::Move && !insn.facts.writes.has(Reg(0)));
            let is_read = || kept.is_none_or(|slot| self.slot_is_read(slot, &[]));
            if self.is_read(returned, at, &insn.facts) && is_read() || is_call && self.is_argument(returned) {
                fate = Fate::Used;
            } else if insn.flow == Flow::Return {
                fate = fate.max(Fate::Passed);
            }
            fate != Fate::Used && !self.is_written(returned, at, &insn.facts)
        });
        // The second half of a result that is as long as two registers.
        let halves: &[Holder] = match (kind, self.image.arch) {
            (0, Arch::X86_64) => &[Holder::General(Reg(2))],
            (0, _) => &[Holder::General(Reg(1))],
            _ => &[Holder::Vector(1), Holder::Vector(2), Holder::Vector(3)],
        };
        for half in halves {
            self.after(call, |at, insn| {
                if self.is_read(*half, at, &insn.facts) {
                    fate = Fate::Used;
                }
                fate != Fate::Used && !self.is_written(*half, at, &insn.facts)
            });
        }
        fate
    }

    /// The instruction that makes what is in the register at a return. `nothing`: on some path there is none.
    fn made(&self, returned: Holder, nothing: &mut bool) -> Option<u64> {
        let blocks = &self.cfg.blocks;
        let ends = |end: usize| end.checked_sub(1).and_then(|at| self.cfg.insns.get(at));
        let mut work: Vec<(usize, Holder, Vec<usize>)> = (0..blocks.len())
            .filter(|&at| blocks.get(at).and_then(|b| ends(b.end)).is_some_and(|insn| insn.flow == Flow::Return))
            .map(|at| (at, returned, Vec::new()))
            .collect();
        let mut seen = BTreeSet::new();
        let mut made = None;
        'paths: while let Some((block, mut holder, mut copies)) = work.pop() {
            let Some(b) = blocks.get(block).filter(|_| seen.insert((block, holder))) else { continue };
            for at in (b.first..b.end).rev() {
                let Some(insn) = self.cfg.insns.get(at) else { continue };
                if self.is_written(holder, at, &insn.facts) {
                    if let Some(from) = self.copied(at, insn, holder) {
                        holder = from;
                        copies.push(at);
                        continue;
                    }
                    if self.is_work(insn) && !self.is_for_more(at, holder, &copies) {
                        made = made.max(Some(insn.address));
                    }
                    continue 'paths;
                }
                // Left over from other work, or not only a result.
                if copies.is_empty() && self.is_read(holder, at, &insn.facts) {
                    continue 'paths;
                }
            }
            if block == 0 && holder == Holder::General(Reg(0)) && self.image.arch == Arch::X86_64 {
                *nothing = true;
            }
            work.extend(b.before.iter().map(|&before| (before, holder, copies.clone())));
        }
        made
    }

    /// Whether what the instruction makes is read by more than the return, or its flags are.
    fn is_for_more(&self, at: usize, holder: Holder, copies: &[usize]) -> bool {
        let mut read = false;
        self.after(at, |at, insn| {
            let facts = &insn.facts;
            let (reads, writes) = (self.is_read(holder, at, facts), self.is_written(holder, at, facts));
            if copies.contains(&at) {
                return true;
            }
            let given =
                matches!(insn.flow, Flow::Call(_) | Flow::LastCall(_) | Flow::TailCall(_) | Flow::TailBranch(_))
                    && self.is_argument(holder);
            // A sum that goes on reads itself.
            read |= given || reads && !writes;
            !read && !writes
        });
        let slots = copies.iter().filter_map(|&at| self.slot(at));
        // A `seto` before the `jo` of the same check is left over.
        let is_check = self.cfg.insns.get(at).is_some_and(|insn| isa::reads_flags(self.image, self.function, insn));
        read || self.flags_are_read(at)
            || is_check && self.flags_go_on(at)
            || slots.into_iter().any(|slot| self.slot_is_read(slot, copies))
    }

    /// Whether the instruction works something out, for one register. A constant costs nothing, and what comes out of the
    /// stack frame can be an argument.
    fn is_work(&self, insn: &Insn) -> bool {
        let facts = &insn.facts;
        let one = facts.writes.0.count_ones() + facts.vectors_written.0.count_ones() == 1;
        let constant = facts.reads.0 == 0 && facts.vectors_read.0 == 0 && facts.mem.is_none();
        let from_frame = |base: Reg| {
            let makes = |insn: &Insn| insn.facts.frame_address.is_some() && insn.facts.writes.has(base);
            base == Reg::SP || base == Reg::BP || self.cfg.insns.iter().any(makes)
        };
        one && !constant
            && insn.flow == Flow::Next
            && facts.sp_change == 0
            && !matches!(facts.class, Class::Block | Class::Other)
            && !facts.mem.is_some_and(|mem| mem.write)
            && !(facts.class == Class::Move && facts.mem.and_then(|mem| mem.base).is_some_and(from_frame))
    }

    pub(super) fn flags_are_read(&self, at: usize) -> bool {
        let sets = |insn: &Insn| isa::sets_flags(self.image, self.function, insn);
        self.cfg.insns.get(at).is_some_and(sets) && self.flags_go_on(at)
    }

    /// Whether something after the instruction reads the flags that are there then.
    fn flags_go_on(&self, at: usize) -> bool {
        let sets = |insn: &Insn| isa::sets_flags(self.image, self.function, insn);
        let mut read = false;
        self.after(at, |_, insn| {
            read |= isa::reads_flags(self.image, self.function, insn);
            let ends = matches!(insn.flow, Flow::Call(_) | Flow::LastCall(_) | Flow::TailCall(_) | Flow::Return);
            !read && !ends && !sets(insn)
        });
        read
    }
}

/// The register that the instruction copies, when it does nothing else.
fn copied(insn: &Insn) -> Option<Reg> {
    let facts = &insn.facts;
    let sum = facts.sets.filter(|sum| sum.index.is_none() && sum.disp == 0 && facts.mem.is_none())?;
    sum.base.filter(|&base| base != sum.to && facts.class == Class::Move)
}
