//! What each loop does, and what is done outside the loops.

use std::collections::{BTreeMap, BTreeSet};

use crate::model::{Block, Callee, Cfg, Check, CheckKind, Class, Flow, Image, Insn, Loop, Mem, Reg, Shape, Spills};

/// How many blocks a check is followed through to the call that does not return.
const PANIC_PATH: usize = 8;

/// How many blocks a branch is followed through to the inner loop that they make ready.
const PREHEADER_PATH: usize = 8;

/// Loops with more blocks than this have no stride: finding the blocks of every turn is quadratic.
const STRIDE_BLOCKS: usize = 512;

/// One shape for each loop, then the one of the instructions in no loop.
#[must_use]
pub fn shapes(image: &Image, cfg: &Cfg, loops: &[Loop], spills: &Spills) -> (Vec<Shape>, Shape) {
    // The innermost loop of a block is the smallest one that holds it.
    let mut owner: Vec<Option<(usize, usize)>> = vec![None; cfg.blocks.len()];
    for (index, one) in loops.iter().enumerate() {
        for &block in &one.blocks {
            if let Some(slot) = owner.get_mut(block)
                && slot.is_none_or(|(_, size)| one.blocks.len() < size)
            {
                *slot = Some((index, one.blocks.len()));
            }
        }
    }
    let mut own: Vec<Vec<usize>> = vec![Vec::new(); loops.len()];
    let mut free = Vec::new();
    for (index, (block, slot)) in cfg.blocks.iter().zip(&owner).enumerate() {
        if block.never_returns {
            continue;
        }
        match slot {
            Some((inner, _)) => {
                if let Some(list) = own.get_mut(*inner) {
                    list.push(index);
                }
            }
            None => free.push(index),
        }
    }
    // WHY: without a frame pointer, rbp is a register like any other.
    let framed = cfg.insns.iter().any(|insn| {
        insn.facts.writes.has(Reg::BP) && insn.facts.frame_address.is_some_and(|address| address.base == Reg::SP)
    });
    let of = |around, blocks: &[usize]| shape(image, cfg, around, blocks, spills, framed);
    let of_loops = loops.iter().zip(&own).map(|(one, blocks)| of(Some(one), blocks)).collect();
    (of_loops, of(None, &free))
}

/// The shape of the blocks `own`: those of `around` that are in no inner loop, or those in no loop.
fn shape(image: &Image, cfg: &Cfg, around: Option<&Loop>, own: &[usize], spills: &Spills, framed: bool) -> Shape {
    let written = around.map_or([0; 64], |one| writes(cfg, one));
    let mut shape = Shape { copies: 1, ..Shape::default() };
    let mut accesses = Vec::new();
    let mut work: BTreeMap<(Class, u16), u32> = BTreeMap::new();
    for &block in own {
        let Some(here) = cfg.blocks.get(block) else { continue };
        for (index, insn) in (here.first..).zip(cfg.insns_of(block)) {
            let facts = &insn.facts;
            shape.insns = shape.insns.saturating_add(1);
            if !matches!(facts.class, Class::Control | Class::Nothing) {
                let count = shape.classes.entry(facts.class).or_default();
                *count = count.saturating_add(1);
            }
            // `Move` and `IntAdd` are the loop's own as much as its work.
            let call = matches!(insn.flow, Flow::Call(_));
            if call || !matches!(facts.class, Class::Move | Class::Control | Class::IntAdd | Class::Nothing) {
                let count = work.entry((facts.class, facts.kind)).or_default();
                *count = count.saturating_add(1);
            }
            shape.packed = shape.packed.max(facts.packed);
            if facts.class == Class::IntDiv {
                shape.divisions.push(insn.address);
            }
            if around.is_some() && facts.class == Class::Shuffle {
                shape.shuffles.push(insn.address);
            }
            match insn.flow {
                Flow::Call(target) => shape.calls.push(callee(image, insn.address, target)),
                Flow::TailCall(Some(target)) | Flow::TailBranch(target) if around.is_none() => {
                    shape.calls.push(callee(image, insn.address, Some(target)));
                }
                _ => {}
            }
            let spill_store = spills.stores.contains(&index);
            let spill_load = spills.loads.contains(&index);
            if spill_store {
                shape.spill_stores.push(insn.address);
            }
            if spill_load {
                shape.spill_loads.push(insn.address);
            }
            let Some(mem) = facts.mem else { continue };
            let stack =
                !spills.shared.contains(&index) && (mem.base == Some(Reg::SP) || (framed && mem.base == Some(Reg::BP)));
            if mem.read && !spill_load {
                shape.loads = shape.loads.saturating_add(1);
                let constant = mem.base.is_none() && mem.index.is_none();
                if around.is_some() && !stack && !constant && invariant(&mem, &written) {
                    shape.fixed_loads.push(insn.address);
                }
            }
            if mem.write && !spill_store {
                shape.stores = shape.stores.saturating_add(1);
                if around.is_some() && !stack && invariant(&mem, &written) {
                    shape.fixed_stores.push(insn.address);
                }
            }
            if !spill_store && !spill_load {
                accesses.push((mem, facts.class));
            }
        }
        let check = check(image, cfg, here);
        if let Some(one) = around {
            if let Some(address) = exit(cfg, one, here) {
                shape.exits.push(address);
            } else if check.is_none()
                && let Some(address) = choice(cfg, one, own, here)
            {
                shape.branches.push(address);
            }
        }
        shape.checks.extend(check);
    }
    if let Some(one) = around {
        shape.branches_passed = most_passed(cfg, one, &shape.branches);
        shape.stride = stride(cfg, one, own, &written, &accesses);
        shape.copies = copies(&accesses, shape.stride, &work);
    }
    shape
}

fn callee(image: &Image, address: u64, target: Option<u64>) -> Callee {
    let name = target.and_then(|at| image.name_at(at)).map(str::to_owned);
    Callee { address, target, name }
}

fn never_returns(cfg: &Cfg, block: usize) -> bool {
    cfg.blocks.get(block).is_some_and(|b| b.never_returns)
}

fn last_insn<'a>(cfg: &'a Cfg, block: &Block) -> Option<&'a Insn> {
    cfg.insns.get(block.first..block.end)?.last()
}

/// The check that the block ends in: a branch of which one way never returns and another does.
fn check(image: &Image, cfg: &Cfg, block: &Block) -> Option<Check> {
    let last = last_insn(cfg, block)?;
    if !matches!(last.flow, Flow::Branch(_) | Flow::Switch(_)) {
        return None;
    }
    if block.next.iter().all(|&next| never_returns(cfg, next)) {
        return None;
    }
    let mut at = block.next.iter().copied().find(|&next| never_returns(cfg, next))?;
    let mut name = None;
    for _ in 0..PANIC_PATH {
        let call = cfg.insns_of(at).iter().find_map(|insn| match insn.flow {
            Flow::LastCall(target) => Some(target),
            _ => None,
        });
        if let Some(target) = call {
            name = target.and_then(|to| image.name_at(to));
            break;
        }
        match cfg.blocks.get(at).map(|b| b.next.as_slice()) {
            Some(&[next]) => at = next,
            _ => break,
        }
    }
    let kind = name.and_then(crate::names::check_kind).unwrap_or(CheckKind::Other);
    Some(Check { address: last.address, kind, name: name.map(str::to_owned) })
}

/// The address of the branch by which the block leaves the loop.
fn exit(cfg: &Cfg, around: &Loop, block: &Block) -> Option<u64> {
    let last = last_insn(cfg, block)?;
    let leaves = matches!(last.flow, Flow::TailBranch(_))
        || block.next.iter().any(|&next| around.blocks.binary_search(&next).is_err() && !never_returns(cfg, next));
    leaves.then_some(last.address)
}

/// The address of the branch by which the block chooses between two paths of one turn: neither goes straight back to
/// the header or into an inner loop. `own` are the blocks of the loop that are in no inner one, sorted.
fn choice(cfg: &Cfg, around: &Loop, own: &[usize], block: &Block) -> Option<u64> {
    let last = last_insn(cfg, block)?;
    let chooses = matches!(last.flow, Flow::Branch(_))
        && block.next.len() > 1
        && !block.next.contains(&around.header)
        && !block.next.iter().any(|&next| enters_inner(cfg, around, own, next));
    chooses.then_some(last.address)
}

/// The most of these branches that are on one way through the loop, from the header until it comes back to it or leaves.
fn most_passed(cfg: &Cfg, around: &Loop, branches: &[u64]) -> u32 {
    if branches.is_empty() {
        return 0;
    }
    // Blocks that are left for good, with the most branches from there on. A block that is open and met again is the
    // start of an inner loop, whose way back is not followed.
    let mut done: BTreeMap<usize, u32> = BTreeMap::new();
    let mut open = BTreeSet::from([around.header]);
    let mut path = vec![(around.header, 0_usize)];
    while let Some((at, way)) = path.pop() {
        let Some(here) = cfg.blocks.get(at) else { continue };
        if let Some(&next) = here.next.get(way) {
            path.push((at, way.saturating_add(1)));
            if around.blocks.binary_search(&next).is_ok() && open.insert(next) {
                path.push((next, 0));
            }
            continue;
        }
        let after = here.next.iter().filter_map(|next| done.get(next)).max().copied().unwrap_or(0);
        let own = last_insn(cfg, here).is_some_and(|last| branches.contains(&last.address));
        done.insert(at, after.saturating_add(u32::from(own)));
    }
    done.get(&around.header).copied().unwrap_or(0)
}

/// Whether the block is in an inner loop, or is on the way into one that only this way takes.
fn enters_inner(cfg: &Cfg, around: &Loop, own: &[usize], mut at: usize) -> bool {
    for _ in 0..PREHEADER_PATH {
        if around.blocks.binary_search(&at).is_err() || never_returns(cfg, at) {
            return false;
        }
        if own.binary_search(&at).is_err() {
            return true;
        }
        let Some(here) = cfg.blocks.get(at) else { return false };
        // WHY: where paths meet again, what follows belongs to all of them and not to this branch.
        match (here.before.as_slice(), here.next.as_slice()) {
            (&[_], &[next]) if next != around.header => at = next,
            _ => return false,
        }
    }
    false
}

/// How many instructions of the whole loop write each register.
fn writes(cfg: &Cfg, around: &Loop) -> [u32; 64] {
    let mut counts = [0_u32; 64];
    for insn in around.blocks.iter().flat_map(|&block| cfg.insns_of(block)) {
        for (number, count) in (0..).zip(counts.iter_mut()) {
            // A call leaves the stack pointer as it was.
            let kept = Reg(number) == Reg::SP && matches!(insn.flow, Flow::Call(_));
            if insn.facts.writes.has(Reg(number)) && !kept {
                *count = count.saturating_add(1);
            }
        }
    }
    counts
}

fn count_of(written: &[u32; 64], reg: Reg) -> u32 {
    written.get(usize::from(reg.0 & 63)).copied().unwrap_or_default()
}

/// Whether the address is the same in every turn of the loop.
fn invariant(mem: &Mem, written: &[u32; 64]) -> bool {
    [mem.base, mem.index].into_iter().flatten().all(|reg| count_of(written, reg) == 0)
}

/// Whether no path goes from the header round to the header without this block.
fn in_every_turn(cfg: &Cfg, around: &Loop, block: usize) -> bool {
    if block == around.header {
        return true;
    }
    let mut seen = BTreeSet::new();
    let mut open = vec![around.header];
    while let Some(at) = open.pop() {
        let Some(here) = cfg.blocks.get(at) else { continue };
        for &next in &here.next {
            if next == around.header {
                return false;
            }
            if next != block && around.blocks.binary_search(&next).is_ok() && seen.insert(next) {
                open.push(next);
            }
        }
    }
    true
}

fn stride(cfg: &Cfg, around: &Loop, own: &[usize], written: &[u32; 64], accesses: &[(Mem, Class)]) -> Option<u64> {
    if around.blocks.len() > STRIDE_BLOCKS {
        return None;
    }
    let mut steps = BTreeMap::new();
    for &block in own {
        let found: Vec<_> = cfg
            .insns_of(block)
            .iter()
            .filter_map(|insn| insn.facts.step)
            .filter(|step| count_of(written, step.reg) == 1)
            .collect();
        if !found.is_empty() && in_every_turn(cfg, around, block) {
            steps.extend(found.into_iter().map(|step| (step.reg, step.by)));
        }
    }
    let step_of = |reg: Option<Reg>| match reg {
        Some(reg) if count_of(written, reg) != 0 => steps.get(&reg).copied(),
        _ => Some(0),
    };
    let mut counts: BTreeMap<u64, u32> = BTreeMap::new();
    for (mem, _) in accesses {
        if mem.base == Some(Reg::SP) || invariant(mem, written) {
            continue;
        }
        let (Some(base), Some(index)) = (step_of(mem.base), step_of(mem.index)) else { continue };
        let by = base.wrapping_add(index.wrapping_mul(i64::from(mem.scale))).unsigned_abs();
        if by != 0 {
            let count = counts.entry(by).or_default();
            *count = count.saturating_add(1);
        }
    }
    counts.into_iter().max_by_key(|&(by, count)| (count, by)).map(|(by, _)| by)
}

/// Accesses that differ in the displacement only. The class keeps apart the compare and the load of one element,
/// which an unrolled loop can have at displacements of their own.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Alike {
    base: Option<Reg>,
    index: Option<Reg>,
    scale: u8,
    size: u16,
    read: bool,
    write: bool,
    class: Class,
}

fn copies(accesses: &[(Mem, Class)], stride: Option<u64>, work: &BTreeMap<(Class, u16), u32>) -> u32 {
    let mut groups: BTreeMap<Alike, BTreeSet<i64>> = BTreeMap::new();
    for &(mem, class) in accesses {
        if mem.base == Some(Reg::SP) || (mem.base.is_none() && mem.index.is_none()) {
            continue;
        }
        let Mem { base, index, scale, size, read, write, disp } = mem;
        groups.entry(Alike { base, index, scale, size, read, write, class }).or_default().insert(disp);
    }
    // Work is there once for each copy. Counts of 1 are left out: the loop's own compare is one.
    let mut classes: BTreeMap<Class, u32> = BTreeMap::new();
    for (&(class, _), &count) in work {
        let total = classes.entry(class).or_default();
        *total = total.saturating_add(count);
    }
    let least = classes.into_values().filter(|&count| count > 1).min();
    // Compilers do not write every copy the same way, but one operation at least is in all of them.
    let most = work.values().copied().max();
    let mut found: BTreeMap<u32, u32> = BTreeMap::new();
    for disps in groups.values() {
        let mut gaps = disps.iter().zip(disps.iter().skip(1)).map(|(low, high)| high.abs_diff(*low));
        let Some(gap) = gaps.next() else { continue };
        if !gaps.all(|other| other == gap) {
            continue;
        }
        let Ok(members) = u32::try_from(disps.len()) else { continue };
        if stride.is_some_and(|stride| gap.checked_mul(u64::from(members)) != Some(stride)) {
            continue;
        }
        if most.is_some_and(|most| most < members) || (most.is_some() && least.is_none_or(|least| least < members)) {
            continue;
        }
        let count = found.entry(members).or_default();
        *count = count.saturating_add(1);
    }
    found.into_iter().max_by_key(|&(members, count)| (count, members)).map_or(1, |(members, _)| members)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Facts, FrameAddress, RegSet, Step, VecSet};

    const RCX: Reg = Reg(1);
    const R10: Reg = Reg(10);

    fn insn(class: Class, flow: Flow) -> Insn {
        let facts = Facts {
            class,
            packed: 0,
            mem: None,
            reads: RegSet::default(),
            writes: RegSet::default(),
            step: None,
            frame_address: None,
            vectors_read: VecSet::default(),
            vectors_written: VecSet::default(),
            sp_change: 0,
            kind: 0,
        };
        Insn { address: 0, len: 1, flow, facts }
    }

    fn plain(class: Class) -> Insn {
        insn(class, Flow::Next)
    }

    fn access(class: Class, base: Reg, disp: i64, write: bool) -> Insn {
        let mut one = plain(class);
        one.facts.mem = Some(Mem { base: Some(base), index: None, scale: 1, disp, size: 4, read: !write, write });
        one
    }

    fn add(reg: Reg, by: i64) -> Insn {
        let mut one = plain(Class::IntAdd);
        one.facts.writes.add(reg);
        one.facts.step = Some(Step { reg, by });
        one
    }

    /// Addresses are the indexes of the instructions. Each block is its instructions, successors and
    /// `never_returns`.
    fn cfg(blocks: Vec<(Vec<Insn>, Vec<usize>, bool)>) -> Cfg {
        let mut cfg = Cfg::default();
        for (insns, next, never_returns) in blocks {
            let first = cfg.insns.len();
            for (address, mut one) in (first as u64..).zip(insns) {
                one.address = address;
                cfg.insns.push(one);
            }
            cfg.blocks.push(Block { first, end: cfg.insns.len(), next, before: Vec::new(), never_returns });
        }
        for from in 0..cfg.blocks.len() {
            for to in cfg.blocks[from].next.clone() {
                if let Some(block) = cfg.blocks.get_mut(to) {
                    block.before.push(from);
                }
            }
        }
        cfg
    }

    fn lone(header: usize, blocks: Vec<usize>) -> Loop {
        Loop { header, blocks, parent: None, other_entries: Vec::new() }
    }

    fn jump_back() -> Insn {
        insn(Class::Control, Flow::Branch(0))
    }

    #[test]
    fn unrolled_loop_has_stride_copies_and_one_exit() {
        let mut body = Vec::new();
        for disp in [0, 4, 8, 12] {
            body.push(access(Class::Move, R10, disp, false));
            body.push(plain(Class::IntDiv));
            body.push(access(Class::Move, R10, disp, true));
        }
        body.extend([add(R10, 16), plain(Class::Compare), jump_back()]);
        let cfg = cfg(vec![(body, vec![0, 1], false), (vec![insn(Class::Control, Flow::Return)], vec![], false)]);
        let (loops, outside) = shapes(&Image::default(), &cfg, &[lone(0, vec![0])], &Spills::default());
        let shape = &loops[0];
        assert_eq!(shape.stride, Some(16));
        assert_eq!(shape.copies, 4);
        assert_eq!(shape.divisions, [1, 4, 7, 10]);
        assert_eq!((shape.loads, shape.stores), (4, 4));
        assert!(shape.fixed_stores.is_empty());
        assert_eq!(shape.exits, [14]);
        assert_eq!(outside.insns, 1);
        assert_eq!(outside.copies, 1);
    }

    #[test]
    fn fields_of_a_struct_are_not_copies() {
        let body = vec![
            access(Class::FloatMul, R10, 0, false),
            access(Class::FloatMul, R10, 8, false),
            access(Class::FloatMul, R10, 16, false),
            access(Class::FloatAdd, R10, 4, false),
            access(Class::FloatAdd, R10, 12, false),
            add(R10, 24),
            jump_back(),
        ];
        let cfg = cfg(vec![(body, vec![0], false)]);
        let (loops, _) = shapes(&Image::default(), &cfg, &[lone(0, vec![0])], &Spills::default());
        assert_eq!(loops[0].stride, Some(24));
        assert_eq!(loops[0].copies, 1);
    }

    #[test]
    fn fixed_stores_and_spills() {
        let body = vec![
            access(Class::Move, RCX, 0, true),
            access(Class::Move, Reg::SP, 8, true),
            access(Class::Move, Reg::SP, 16, false),
            access(Class::Move, R10, 0, false),
            add(R10, 8),
            jump_back(),
        ];
        let cfg = cfg(vec![(body, vec![0], false)]);
        let spills = Spills { stores: BTreeSet::from([1]), loads: BTreeSet::from([2]), ..Spills::default() };
        let (loops, _) = shapes(&Image::default(), &cfg, &[lone(0, vec![0])], &spills);
        let shape = &loops[0];
        assert_eq!(shape.fixed_stores, [0]);
        assert_eq!(shape.spill_stores, [1]);
        assert_eq!(shape.spill_loads, [2]);
        assert_eq!((shape.loads, shape.stores), (1, 1));
        assert_eq!(shape.stride, Some(8));
    }

    #[test]
    fn fixed_loads_and_shuffles() {
        let mut constant = access(Class::Move, RCX, 0x4000, false);
        constant.facts.mem = constant.facts.mem.map(|mem| Mem { base: None, ..mem });
        let body = vec![
            access(Class::Move, RCX, 0, false),
            access(Class::Move, R10, 0, false),
            access(Class::Move, Reg::SP, 8, false),
            constant,
            access(Class::Move, Reg::BP, -8, false),
            plain(Class::Shuffle),
            add(R10, 8),
            jump_back(),
        ];
        let lone_loop = [lone(0, vec![0])];
        let without = cfg(vec![(body.clone(), vec![0], false)]);
        let (loops, _) = shapes(&Image::default(), &without, &lone_loop, &Spills::default());
        assert_eq!(loops[0].fixed_loads, [0, 4]);
        assert_eq!(loops[0].shuffles, [5]);
        assert_eq!(loops[0].loads, 5);

        // With a frame pointer, what is read through rbp is on the stack.
        let mut frame = plain(Class::IntAdd);
        frame.facts.writes.add(Reg::BP);
        frame.facts.frame_address = Some(FrameAddress { base: Reg::SP, offset: Some(64) });
        let with = cfg(vec![(body, vec![0, 1], false), (vec![frame], vec![], false)]);
        let (loops, _) = shapes(&Image::default(), &with, &lone_loop, &Spills::default());
        assert_eq!(loops[0].fixed_loads, [0]);
    }

    #[test]
    fn a_store_through_the_frame_pointer_is_to_the_stack() {
        let mut frame = plain(Class::IntAdd);
        frame.facts.writes.add(Reg::BP);
        frame.facts.frame_address = Some(FrameAddress { base: Reg::SP, offset: Some(64) });
        let body = vec![access(Class::Move, Reg::BP, -8, true), jump_back()];
        let cfg = cfg(vec![(body, vec![0, 1], false), (vec![frame], vec![], false)]);
        let (loops, _) = shapes(&Image::default(), &cfg, &[lone(0, vec![0])], &Spills::default());
        assert!(loops[0].fixed_stores.is_empty());
        assert_eq!(loops[0].stores, 1);
    }

    #[test]
    fn branches_that_choose_within_a_turn() {
        // The guard of an inner loop, then a branch round one block, then the way back.
        let cfg = cfg(vec![
            (vec![jump_back()], vec![1, 4], false),
            (vec![plain(Class::Move)], vec![2], false),
            (vec![jump_back()], vec![2, 3], false),
            (vec![plain(Class::Move)], vec![4], false),
            (vec![jump_back()], vec![5, 6], false),
            (vec![plain(Class::Move)], vec![6], false),
            (vec![jump_back()], vec![0, 7], false),
            (vec![insn(Class::Control, Flow::Return)], vec![], false),
        ]);
        let loops = [lone(0, (0..7).collect()), Loop { parent: Some(0), ..lone(2, vec![2]) }];
        let (shapes, _) = shapes(&Image::default(), &cfg, &loops, &Spills::default());
        assert_eq!(shapes[0].branches, [4]);
        assert_eq!(shapes[0].branches_passed, 1);
        assert_eq!(shapes[0].exits, [6]);
        assert!(shapes[1].branches.is_empty());
    }

    #[test]
    fn two_fields_of_one_element_are_no_two_copies() {
        let work = |kind| {
            let mut one = plain(Class::Logic);
            one.facts.kind = kind;
            one
        };
        let copies_of = |kinds: [u16; 2]| {
            let load = |disp| access(Class::Move, R10, disp, false);
            let body = vec![load(0), work(kinds[0]), load(4), work(kinds[1]), add(R10, 8), jump_back()];
            let cfg = cfg(vec![(body, vec![0, 1], false), (vec![insn(Class::Control, Flow::Return)], vec![], false)]);
            shapes(&Image::default(), &cfg, &[lone(0, vec![0])], &Spills::default()).0[0].copies
        };
        assert_eq!(copies_of([1, 2]), 1);
        assert_eq!(copies_of([1, 1]), 2);
    }

    #[test]
    fn a_call_does_not_move_a_variable_on_the_stack() {
        let mut call = insn(Class::Control, Flow::Call(None));
        call.facts.writes.add(Reg::SP);
        let body = vec![access(Class::Move, Reg::SP, 40, true), call, jump_back()];
        let cfg = cfg(vec![(body, vec![0], false)]);
        let of = |spills| shapes(&Image::default(), &cfg, &[lone(0, vec![0])], &spills).0[0].fixed_stores.clone();
        assert_eq!(of(Spills { shared: BTreeSet::from([0]), ..Spills::default() }), [0]);
        assert!(of(Spills::default()).is_empty());
    }

    #[test]
    fn a_question_that_is_written_twice_is_passed_once() {
        // Both ways of the first question ask the second one.
        let cfg = cfg(vec![
            (vec![jump_back()], vec![1, 2], false),
            (vec![jump_back()], vec![3, 4], false),
            (vec![jump_back()], vec![3, 4], false),
            (vec![plain(Class::Move)], vec![4], false),
            (vec![jump_back()], vec![0, 5], false),
            (vec![insn(Class::Control, Flow::Return)], vec![], false),
        ]);
        let (shapes, _) = shapes(&Image::default(), &cfg, &[lone(0, (0..5).collect())], &Spills::default());
        assert_eq!(shapes[0].branches, [0, 1, 2]);
        assert_eq!(shapes[0].branches_passed, 2);
    }

    #[test]
    fn a_branch_back_to_the_header_is_no_choice() {
        let cfg = cfg(vec![
            (vec![jump_back()], vec![1, 2], false),
            (vec![jump_back()], vec![0, 2], false),
            (vec![jump_back()], vec![0, 3], false),
            (vec![insn(Class::Control, Flow::Return)], vec![], false),
        ]);
        let (loops, outside) = shapes(&Image::default(), &cfg, &[lone(0, vec![0, 1, 2])], &Spills::default());
        assert_eq!(loops[0].branches, [0]);
        assert!(outside.branches.is_empty());
    }

    #[test]
    fn check_is_named_and_is_no_exit() {
        let image = Image { names: BTreeMap::from([(0x40, "mystery".to_owned())]), ..Image::default() };
        let cfg = cfg(vec![
            (vec![jump_back()], vec![1, 3], false),
            (vec![add(R10, 1), jump_back()], vec![0, 2], false),
            (vec![insn(Class::Control, Flow::Return)], vec![], false),
            (vec![plain(Class::Move)], vec![4], true),
            (vec![insn(Class::Control, Flow::LastCall(Some(0x40)))], vec![], true),
        ]);
        let (loops, outside) = shapes(&image, &cfg, &[lone(0, vec![0, 1])], &Spills::default());
        let name = Some("mystery".to_owned());
        assert_eq!(loops[0].checks, [Check { address: 0, kind: CheckKind::Other, name }]);
        assert_eq!(loops[0].exits, [2]);
        assert!(loops[0].branches.is_empty());
        assert!(loops[0].calls.is_empty());
        // The panic blocks are counted nowhere.
        assert_eq!(outside.insns, 1);
    }

    #[test]
    fn step_in_a_block_that_is_not_in_every_turn_gives_no_stride() {
        let cfg = cfg(vec![
            (vec![access(Class::Move, R10, 0, false), jump_back()], vec![1, 2], false),
            (vec![add(R10, 4)], vec![2], false),
            (vec![jump_back()], vec![0], false),
        ]);
        let (loops, _) = shapes(&Image::default(), &cfg, &[lone(0, vec![0, 1, 2])], &Spills::default());
        assert_eq!(loops[0].stride, None);
    }

    #[test]
    fn inner_loop_is_counted_once() {
        let cfg = cfg(vec![
            (vec![insn(Class::Control, Flow::Call(None))], vec![1], false),
            (vec![plain(Class::IntMul), jump_back()], vec![1, 2], false),
            (vec![jump_back()], vec![0], false),
        ]);
        let loops = [lone(0, vec![0, 1, 2]), Loop { parent: Some(0), ..lone(1, vec![1]) }];
        let (shapes, outside) = shapes(&Image::default(), &cfg, &loops, &Spills::default());
        assert_eq!((shapes[0].insns, shapes[1].insns, outside.insns), (2, 2, 0));
        assert_eq!(shapes[0].calls, [Callee { address: 0, target: None, name: None }]);
        assert_eq!(shapes[1].exits, [2]);
        assert!(shapes[0].exits.is_empty());
    }

    #[test]
    fn blocks_and_instructions_that_are_not_there_are_left_out() {
        let mut broken = cfg(vec![(vec![jump_back()], vec![7], false)]);
        broken.blocks.push(Block { first: 5, end: 9, next: vec![], before: vec![], never_returns: false });
        let (loops, outside) = shapes(&Image::default(), &broken, &[lone(9, vec![0, 9])], &Spills::default());
        assert_eq!(loops[0].insns, 1);
        assert_eq!(outside.insns, 0);
    }
}
