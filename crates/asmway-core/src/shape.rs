//! What each loop does, and what is done outside the loops.

use std::collections::{BTreeMap, BTreeSet};

use crate::model::{
    Block, Callee, Cfg, Check, CheckKind, Class, Facts, Flow, Image, Insn, Loop, Mem, Reg, Shape, Spills,
};
use crate::turn::Turn;

/// How many blocks a check is followed through to the call that does not return.
const PANIC_PATH: usize = 8;

/// How many blocks a branch is followed through to the inner loop that they make ready.
const PREHEADER_PATH: usize = 8;

/// Loops with more blocks than this are not followed through a turn.
const TURN_BLOCKS: usize = 512;

/// How many compares of one block are held against each other.
const BLOCK_COMPARES: usize = 64;

/// A value with more symbols says too little to follow it.
const VALUE_SYMBOLS: usize = 4;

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
    let mut outside = of(None, &free);
    (outside.overlap_tests, outside.overlap_unsure) = overlap_tests(cfg, &free);
    (of_loops, outside)
}

/// A value in a block: what each symbol is multiplied by, never 0, and a constant. A symbol below 64 is what the
/// register of that number held when the block began; any other is a value of which nothing is known.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Value {
    parts: BTreeMap<u64, i64>,
    constant: i64,
}

impl Value {
    fn symbol(symbol: u64) -> Self {
        Self { parts: BTreeMap::from([(symbol, 1)]), constant: 0 }
    }

    fn add(&mut self, other: &Self, times: i64) {
        self.constant = self.constant.wrapping_add(other.constant.wrapping_mul(times));
        for (&symbol, &part) in &other.parts {
            let sum = self.parts.entry(symbol).or_default();
            *sum = sum.wrapping_add(part.wrapping_mul(times));
            if *sum == 0 {
                self.parts.remove(&symbol);
            }
        }
    }

    /// The symbol of a value that is one thing and a constant, as an address into an array is.
    fn pointer(&self) -> Option<u64> {
        let mut parts = self.parts.iter();
        match (parts.next(), parts.next()) {
            (Some((&symbol, 1)), None) => Some(symbol),
            _ => None,
        }
    }
}

/// Whether a value is one thing less another, as the distance between two addresses is.
fn distance(value: &Value) -> bool {
    let mut parts = value.parts.values().copied().collect::<Vec<i64>>();
    parts.sort_unstable();
    parts == [-1, 1]
}

fn held_in(held: &BTreeMap<Reg, Value>, reg: Reg) -> Value {
    held.get(&reg).cloned().unwrap_or_else(|| Value::symbol(reg.0.into()))
}

/// Whether the two compares hold each of two addresses against the end of the other's range: `a` and `b + n`, `b` and
/// `a + n`.
fn crossed(first: &(Value, Value), second: &(Value, Value)) -> bool {
    let ways = |(a, b): &(Value, Value)| [(a.clone(), b.clone()), (b.clone(), a.clone())];
    ways(first).iter().any(|(start, end)| {
        ways(second).iter().any(|(other, other_end)| {
            let (Some(one), Some(two)) = (start.pointer(), other.pointer()) else { return false };
            let mut length = end.clone();
            length.add(other, -1);
            let mut other_length = other_end.clone();
            other_length.add(start, -1);
            one != two
                && length == other_length
                && !length.parts.is_empty()
                && !length.parts.contains_key(&one)
                && !length.parts.contains_key(&two)
        })
    })
}

/// The addresses of the compares that test ranges for overlap. Both of a pair have to be in one block, which is so
/// where the compiler joins the answers before it branches.
///
/// Also whether a distance is compared, which can be such a test written another way, or the test of a length.
fn overlap_tests(cfg: &Cfg, blocks: &[usize]) -> (Vec<u64>, bool) {
    let mut found = BTreeSet::new();
    let mut unsure = false;
    for &block in blocks {
        let mut held: BTreeMap<Reg, Value> = BTreeMap::new();
        let mut compares: Vec<(u64, (Value, Value))> = Vec::new();
        for (index, insn) in (1_u64..).zip(cfg.insns_of(block)) {
            let facts = &insn.facts;
            if facts.class == Class::Compare && facts.mem.is_none() && facts.vectors_read.0 == 0 {
                let mut read = (0..64).map(Reg).filter(|&reg| facts.reads.has(reg));
                unsure |= read.clone().any(|reg| distance(&held_in(&held, reg)));
                if let (Some(a), Some(b), None) = (read.next(), read.next(), read.next()) {
                    let compare = (held_in(&held, a), held_in(&held, b));
                    for (address, _) in compares.iter().filter(|(_, earlier)| crossed(earlier, &compare)) {
                        found.extend([*address, insn.address]);
                    }
                    if compares.len() < BLOCK_COMPARES {
                        compares.push((insn.address, compare));
                    }
                }
            }
            let set = facts.sets.map(|sum| {
                let mut value = Value { parts: BTreeMap::new(), constant: sum.disp };
                for (reg, times) in [(sum.base, 1), (sum.index, sum.scale)] {
                    if let Some(reg) = reg {
                        value.add(&held_in(&held, reg), times);
                    }
                }
                (sum.to, value)
            });
            for reg in (0..64).map(Reg).filter(|&reg| facts.writes.has(reg)) {
                let unknown = index.wrapping_mul(64).wrapping_add(reg.0.into());
                held.insert(reg, Value::symbol(unknown));
            }
            if let Some((to, value)) = set
                && value.parts.len() <= VALUE_SYMBOLS
            {
                held.insert(to, value);
            }
        }
    }
    (found.into_iter().collect(), unsure)
}

/// The shape of the blocks `own`: those of `around` that are in no inner loop, or those in no loop.
fn shape(image: &Image, cfg: &Cfg, around: Option<&Loop>, own: &[usize], spills: &Spills, framed: bool) -> Shape {
    let turn = around.filter(|one| one.blocks.len() <= TURN_BLOCKS).map(|one| Turn::of(cfg, one, own));
    let written = around.map_or([0; 64], |one| writes(cfg, one));
    let fixed = |index: usize, mem: &Mem| {
        let known = turn.as_ref().and_then(|turn| turn.grows(turn.address(index)?));
        invariant(mem, &written) || known == Some(0)
    };
    let mut shape = Shape { copies: 1, ..Shape::default() };
    let mut accesses = Vec::new();
    let mut work: BTreeMap<(Class, u16), u32> = BTreeMap::new();
    for &block in own {
        let Some(here) = cfg.blocks.get(block) else { continue };
        for (index, insn) in (here.first..).zip(cfg.insns_of(block)) {
            let facts = &insn.facts;
            shape.insns = shape.insns.saturating_add(1);
            // What comes out the same in every turn is no work on an element, though the compiler left it in the loop.
            let same = around.is_some() && comes_out_the_same(facts, &written);
            if !same && !matches!(facts.class, Class::Control | Class::Nothing) {
                let count = shape.classes.entry(facts.class).or_default();
                *count = count.saturating_add(1);
            }
            // `Move` and `IntAdd` are the loop's own as much as its work.
            let call = matches!(insn.flow, Flow::Call(_));
            let works = !matches!(facts.class, Class::Move | Class::Control | Class::IntAdd | Class::Nothing);
            if call || (works && !same) {
                let count = work.entry((facts.class, facts.kind)).or_default();
                *count = count.saturating_add(1);
            }
            if !passes_on(facts) {
                shape.packed = shape.packed.max(facts.packed);
            }
            match facts.class {
                Class::IntDiv => shape.divisions.push(insn.address),
                Class::FloatDiv => shape.float_divisions.push(insn.address),
                _ => {}
            }
            if around.is_some() && facts.class == Class::Shuffle {
                shape.shuffles.push(insn.address);
            }
            if around.is_some() && facts.class == Class::Convert && facts.packed == 0 {
                shape.conversions.push(insn.address);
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
                let sum = turn.as_ref().and_then(|turn| turn.address(index));
                let constant =
                    (mem.base.is_none() && mem.index.is_none()) || sum.is_some_and(|sum| sum.parts().next().is_none());
                if around.is_some() && !stack && !constant && fixed(index, &mem) {
                    shape.fixed_loads.push(insn.address);
                }
            }
            if mem.write && !spill_store {
                shape.stores = shape.stores.saturating_add(1);
                if around.is_some() && !stack && fixed(index, &mem) {
                    shape.fixed_stores.push(insn.address);
                }
            }
            if !spill_store && !spill_load {
                accesses.extend(Access::of(turn.as_ref(), index, mem, facts));
                shape.any_step |= mem.read
                    && turn.as_ref().is_some_and(|t| t.address(index).is_some_and(|sum| t.grows_by_a_register(sum)));
            }
        }
        let check = check(image, cfg, here);
        if let Some(one) = around {
            if let Some(address) = exit(cfg, one, here) {
                add_exit(&mut shape, cfg, one, here, address);
            } else if check.is_none()
                && let Some(address) = choice(cfg, one, own, here)
            {
                shape.branches.push(address);
            }
        }
        shape.checks.extend(check);
    }
    if let Some(one) = around {
        // WHY: a break out of an inner loop can leave this one too.
        for &block in one.blocks.iter().filter(|block| own.binary_search(block).is_err()) {
            let Some(here) = cfg.blocks.get(block).filter(|here| !here.never_returns) else { continue };
            if let Some(address) = exit(cfg, one, here) {
                add_exit(&mut shape, cfg, one, here, address);
            }
        }
        shape.exits.sort_unstable();
        shape.branches_passed = most_passed(cfg, one, &shape.branches);
        shape.shuffles_passed = most_passed(cfg, one, &shape.shuffles);
        shape.conversions_passed = most_passed(cfg, one, &shape.conversions);
        shape.stride = stride(&accesses);
        let steps: Vec<i64> = turn.iter().flat_map(Turn::steps).collect();
        shape.copies = copies(&accesses, shape.stride, shape.any_step, &steps, &work);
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

fn add_exit(shape: &mut Shape, cfg: &Cfg, around: &Loop, block: &Block, address: u64) {
    shape.exits.push(address);
    if goes_round(cfg, around, block) {
        shape.latches = shape.latches.saturating_add(1);
    }
}

/// Whether a way out of the block leads to the next turn, at once or by a jump that does nothing else.
fn goes_round(cfg: &Cfg, around: &Loop, block: &Block) -> bool {
    block.next.iter().any(|&next| {
        next == around.header
            || (matches!(cfg.insns_of(next), [Insn { flow: Flow::Jump(_), .. }])
                && cfg.blocks.get(next).is_some_and(|jump| jump.next.as_slice() == [around.header]))
    })
}

/// The address of the branch by which the block chooses between two paths of one turn: neither goes into an inner loop.
/// One of them can be the way back to the header. `own` are the blocks of the loop that are in no inner one, sorted.
fn choice(cfg: &Cfg, around: &Loop, own: &[usize], block: &Block) -> Option<u64> {
    let last = last_insn(cfg, block)?;
    let chooses = matches!(last.flow, Flow::Branch(_))
        && block.next.len() > 1
        && !block.next.iter().any(|&next| next != around.header && enters_inner(cfg, around, own, next));
    chooses.then_some(last.address)
}

/// The most of the instructions at these addresses that are on one way through the loop, from the header until it comes back to it or leaves.
fn most_passed(cfg: &Cfg, around: &Loop, counted: &[u64]) -> u32 {
    if counted.is_empty() {
        return 0;
    }
    let counted: BTreeSet<u64> = counted.iter().copied().collect();
    // Blocks that are left for good, with the most of them from there on. A block that is open and met again is the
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
        let own = cfg.insns_of(at).iter().filter(|insn| counted.contains(&insn.address)).count();
        done.insert(at, after.saturating_add(u32::try_from(own).unwrap_or(u32::MAX)));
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

/// Whether the instruction only computes, from general registers that the loop does not write.
fn comes_out_the_same(facts: &Facts, written: &[u32; 64]) -> bool {
    let from = facts.reads.0;
    facts.mem.is_none()
        && from != 0
        && facts.vectors_read.0 == 0
        && facts.writes.0 != 0
        && (0..64).map(Reg).filter(|&reg| facts.reads.has(reg)).all(|reg| count_of(written, reg) == 0)
}

/// Whether the instruction only hands a vector register on, or clears one. Its width says nothing about that of the work.
fn passes_on(facts: &Facts) -> bool {
    facts.class == Class::Move
        && facts.mem.is_none()
        && facts.reads.0 == 0
        && facts.writes.0 == 0
        && facts.vectors_read.0.count_ones() <= 1
}

/// Whether the address is the same in every turn of the loop.
fn invariant(mem: &Mem, written: &[u32; 64]) -> bool {
    [mem.base, mem.index].into_iter().flatten().all(|reg| count_of(written, reg) == 0)
}

/// One load or store of a turn.
struct Access {
    alike: Alike,
    disp: i64,
    /// How far the address gets from one turn to the next. `None`: not known, or the stack.
    by: Option<u64>,
}

/// Accesses that differ in the displacement only. The class keeps apart the compare and the load of one element,
/// which an unrolled loop can have at displacements of their own.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Alike {
    /// Registers with what each is multiplied by: at the start of the turn where that is known.
    parts: Vec<(Reg, i64)>,
    size: u16,
    read: bool,
    write: bool,
    class: Class,
}

impl Access {
    /// Two for an instruction that loads or stores two vectors.
    fn of(turn: Option<&Turn>, index: usize, mem: Mem, facts: &Facts) -> impl Iterator<Item = Self> + use<> {
        let Mem { base, index: by, scale, disp, size, read, write } = mem;
        let vector = u16::from(facts.packed);
        let pair = vector != 0 && size == vector.saturating_mul(2);
        let size = if pair { vector } else { size };
        let sum = turn.and_then(|turn| turn.address(index));
        let raw = || base.map(|reg| (reg, 1)).into_iter().chain(by.map(|reg| (reg, i64::from(scale)))).collect();
        let parts = sum.map_or_else(raw, |sum| sum.parts().collect());
        let by = turn.zip(sum).filter(|_| base != Some(Reg::SP)).and_then(|(turn, sum)| turn.grows(sum));
        let alike = Alike { parts, size, read, write, class: facts.class };
        let disp = sum.map_or(disp, |sum| sum.constant);
        let by = by.map(i64::unsigned_abs);
        let second = pair.then(|| disp.wrapping_add(size.into()));
        [Some(disp), second].into_iter().flatten().map(move |disp| Self { alike: alike.clone(), disp, by })
    }

    fn on_stack(&self) -> bool {
        self.alike.parts.iter().any(|&(reg, _)| reg == Reg::SP)
    }
}

/// How far most of the accesses get in one turn.
fn stride(accesses: &[Access]) -> Option<u64> {
    let mut counts: BTreeMap<u64, u32> = BTreeMap::new();
    for by in accesses.iter().filter_map(|access| access.by).filter(|&by| by != 0) {
        let count = counts.entry(by).or_default();
        *count = count.saturating_add(1);
    }
    counts.into_iter().max_by_key(|&(by, count)| (count, by)).map(|(by, _)| by)
}

/// How many times the body is there. `steps` are the constants by which registers grow in a turn.
fn copies(
    accesses: &[Access],
    stride: Option<u64>,
    any_step: bool,
    steps: &[i64],
    work: &BTreeMap<(Class, u16), u32>,
) -> u32 {
    // WHY: what every copy adds to a register comes to a multiple of the copies in one turn. So a counter that steps by
    // 1, or an output that gets on by 3 where the copies would be 4, shows that the body is not there that often.
    let fits = |copies: u32| steps.iter().all(|by| by.unsigned_abs().checked_rem(copies.into()) == Some(0));
    let mut groups: BTreeMap<Alike, BTreeSet<i64>> = BTreeMap::new();
    for access in accesses.iter().filter(|access| !access.on_stack() && !access.alike.parts.is_empty()) {
        groups.entry(access.alike.clone()).or_default().insert(access.disp);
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
    // Gathering the fields of one element takes several shuffles.
    let apart = work.iter().filter(|((class, _), _)| *class != Class::Shuffle).map(|(_, &count)| count).max();
    let worked = |copies: u32| {
        fits(copies) && most.is_none_or(|most| most >= copies && least.is_some_and(|least| least >= copies))
    };
    let mut found: BTreeMap<u32, u32> = BTreeMap::new();
    for disps in groups.values() {
        let Ok(members) = u32::try_from(disps.len()) else { continue };
        // An element can have several fields, so that there are fewer copies than places.
        let several = (2..=members).rev().filter(|copies| members.checked_rem(*copies) == Some(0));
        let copies = match stride {
            Some(stride) => several.into_iter().find(|&copies| {
                // With fields, no operation is there more often than there are copies: else it is unknown what repeats.
                repeats(disps, stride, copies) && worked(copies) && (copies == members || apart == Some(copies))
            }),
            // Places side by side are more often fields of one element than copies. Without a stride, only a step that
            // the program chooses leaves room for copies.
            None => (any_step && even(disps)).then_some(members).filter(|&copies| copies > 1 && worked(copies)),
        };
        let Some(copies) = copies else { continue };
        let count = found.entry(copies).or_default();
        *count = count.saturating_add(1);
    }
    found.into_iter().max_by_key(|&(copies, count)| (count, copies)).map_or(1, |(copies, _)| copies)
}

/// Whether the places of one turn are those of one copy, again and again.
fn repeats(disps: &BTreeSet<i64>, stride: u64, copies: u32) -> bool {
    let Some(shift) = stride.checked_div(copies.into()).filter(|_| stride.checked_rem(copies.into()) == Some(0)) else {
        return false;
    };
    let (Ok(stride), Ok(shift)) = (i64::try_from(stride), i64::try_from(shift)) else { return false };
    let within = |disp: i64| disp.checked_rem_euclid(stride);
    let places: BTreeSet<_> = disps.iter().map(|&disp| within(disp)).collect();
    places.len() == disps.len() && disps.iter().all(|&disp| places.contains(&within(disp.wrapping_add(shift))))
}

/// Whether each of the places is as far from the next.
fn even(disps: &BTreeSet<i64>) -> bool {
    let mut gaps = disps.iter().zip(disps.iter().skip(1)).map(|(low, high)| high.abs_diff(*low));
    gaps.next().is_some_and(|first| gaps.all(|gap| gap == first))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{FrameAddress, RegSet, Sum, VecSet};

    const RCX: Reg = Reg(1);
    const R10: Reg = Reg(10);

    fn insn(class: Class, flow: Flow) -> Insn {
        let facts = Facts {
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
        one.facts.sets = Some(Sum { to: reg, base: Some(reg), index: None, scale: 1, disp: by });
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
    fn scalar_conversions_are_those_in_loops() {
        let mut vector = plain(Class::Convert);
        vector.facts.packed = 16;
        let body = vec![plain(Class::Convert), vector, jump_back()];
        let cfg = cfg(vec![(body, vec![0, 1], false), (vec![plain(Class::Convert)], vec![], false)]);
        let (loops, outside) = shapes(&Image::default(), &cfg, &[lone(0, vec![0])], &Spills::default());
        assert_eq!(loops[0].conversions, [0]);
        assert_eq!(loops[0].conversions_passed, 1);
        assert!(outside.conversions.is_empty());
    }

    /// `end = start + 4 * rcx`
    fn end(to: u8, start: u8) -> Insn {
        let mut one = plain(Class::IntAdd);
        one.facts.writes.add(Reg(to));
        one.facts.sets = Some(Sum { to: Reg(to), base: Some(Reg(start)), index: Some(RCX), scale: 4, disp: 0 });
        one
    }

    fn compare(a: u8, b: u8) -> Insn {
        let mut one = plain(Class::Compare);
        one.facts.reads.add(Reg(a));
        one.facts.reads.add(Reg(b));
        one
    }

    fn tests_of(insns: Vec<Insn>) -> Vec<u64> {
        let cfg = cfg(vec![(insns, vec![], false)]);
        shapes(&Image::default(), &cfg, &[], &Spills::default()).1.overlap_tests
    }

    #[test]
    fn two_crossed_compares_test_for_overlap() {
        // r8 = r10 + 4 rcx, r9 = r11 + 4 rcx; r10 against r9, r11 against r8.
        assert_eq!(tests_of(vec![end(8, 10), end(9, 11), compare(10, 9), compare(11, 8)]), [2, 3]);
    }

    #[test]
    fn a_compared_distance_may_be_an_overlap_test() {
        let unsure = |insns| {
            let cfg = cfg(vec![(insns, vec![], false)]);
            shapes(&Image::default(), &cfg, &[], &Spills::default()).1.overlap_unsure
        };
        // r8 = r10 - r11; r8 against a constant.
        let mut less = plain(Class::IntAdd);
        less.facts.writes.add(Reg(8));
        less.facts.sets = Some(Sum { to: Reg(8), base: Some(Reg(10)), index: Some(Reg(11)), scale: -1, disp: 0 });
        let mut limit = plain(Class::Compare);
        limit.facts.reads.add(Reg(8));
        assert!(unsure(vec![less, limit.clone()]));
        assert!(!unsure(vec![limit]));
        assert!(!unsure(vec![end(8, 10), end(9, 11), compare(10, 9), compare(11, 8)]));
    }

    #[test]
    fn other_compares_are_no_overlap_test() {
        // A pointer against its own end, twice.
        assert!(tests_of(vec![end(8, 10), compare(10, 8), compare(8, 10)]).is_empty());
        // One half of a test.
        assert!(tests_of(vec![end(8, 11), compare(10, 8)]).is_empty());
        // Two counts against one limit.
        assert!(tests_of(vec![compare(10, 9), compare(11, 9)]).is_empty());
        // The same compare again.
        assert!(tests_of(vec![compare(10, 9), compare(10, 9)]).is_empty());
        // An end that was written over since.
        let mut load = plain(Class::Move);
        load.facts.writes.add(Reg(8));
        assert!(tests_of(vec![end(8, 10), end(9, 11), compare(10, 9), load, compare(11, 8)]).is_empty());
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
    fn places_side_by_side_are_copies_only_where_the_registers_allow_it() {
        let step = |sum: Option<Sum>| {
            let mut one = plain(Class::IntAdd);
            one.facts.writes.add(R10);
            one.facts.sets = sum;
            one
        };
        let copies_of = |more: Vec<Insn>| {
            let mut body = vec![
                access(Class::Move, R10, 0, false),
                plain(Class::Logic),
                access(Class::Move, R10, 4, false),
                plain(Class::Logic),
            ];
            body.extend(more);
            body.push(jump_back());
            let cfg = cfg(vec![(body, vec![0, 1], false), (vec![insn(Class::Control, Flow::Return)], vec![], false)]);
            shapes(&Image::default(), &cfg, &[lone(0, vec![0])], &Spills::default()).0[0].copies
        };
        let by_register = step(Some(Sum { to: R10, base: Some(R10), index: Some(Reg(11)), scale: 1, disp: 0 }));
        assert_eq!(copies_of(vec![by_register.clone()]), 2);
        assert_eq!(copies_of(vec![by_register.clone(), add(RCX, 2)]), 2);
        assert_eq!(copies_of(vec![by_register, add(RCX, -1)]), 1);
        // No stride and no step by a register.
        assert_eq!(copies_of(vec![step(None)]), 1);
        // With a stride, a register that grows by 3 rules out 2 copies.
        assert_eq!(copies_of(vec![add(R10, 8)]), 2);
        assert_eq!(copies_of(vec![add(R10, 8), add(RCX, 3)]), 1);
    }

    #[test]
    fn latches_are_one_end_and_a_break_of_an_inner_loop_is_an_early_exit() {
        let out = || (vec![insn(Class::Control, Flow::Return)], vec![], false);
        // The header leaves in its middle; two blocks go round or leave, one of them by a jump.
        let twice = cfg(vec![
            (vec![jump_back()], vec![1, 5], false),
            (vec![jump_back()], vec![2, 3], false),
            (vec![jump_back()], vec![0, 5], false),
            (vec![jump_back()], vec![4, 5], false),
            (vec![insn(Class::Control, Flow::Jump(0))], vec![0], false),
            out(),
        ]);
        let (loops, _) = shapes(&Image::default(), &twice, &[lone(0, (0..5).collect())], &Spills::default());
        assert_eq!((loops[0].exits.as_slice(), loops[0].latches), ([0, 2, 3].as_slice(), 2));
        assert_eq!(loops[0].early_exits(), 1);

        let inner = cfg(vec![
            (vec![plain(Class::Move)], vec![1], false),
            (vec![jump_back()], vec![2, 4], false),
            (vec![jump_back()], vec![1, 3], false),
            (vec![jump_back()], vec![0, 4], false),
            out(),
        ]);
        let loops = [lone(0, (0..4).collect()), Loop { parent: Some(0), ..lone(1, vec![1, 2]) }];
        let (shapes, _) = shapes(&Image::default(), &inner, &loops, &Spills::default());
        assert_eq!((shapes[0].exits.as_slice(), shapes[0].early_exits()), ([1, 3].as_slice(), 1));
    }

    #[test]
    fn a_vector_register_that_is_handed_on_gives_no_width() {
        let packed_of = |mem: bool| {
            let mut one = if mem { access(Class::Move, R10, 0, false) } else { plain(Class::Move) };
            one.facts.packed = 16;
            one.facts.vectors_read.add(u8::from(!mem));
            one.facts.vectors_written.add(2);
            let cfg = cfg(vec![(vec![one, jump_back()], vec![0], false)]);
            shapes(&Image::default(), &cfg, &[lone(0, vec![0])], &Spills::default()).0[0].packed
        };
        assert_eq!((packed_of(false), packed_of(true)), (0, 16));
    }

    #[test]
    fn divisions_of_floats_are_kept_apart() {
        let cfg = cfg(vec![(vec![plain(Class::FloatDiv), plain(Class::IntDiv), jump_back()], vec![0], false)]);
        let (loops, _) = shapes(&Image::default(), &cfg, &[lone(0, vec![0])], &Spills::default());
        assert_eq!(loops[0].float_divisions, [0]);
        assert_eq!(loops[0].divisions, [1]);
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
    fn a_branch_back_to_the_header_is_a_choice_when_the_other_way_stays() {
        let cfg = cfg(vec![
            (vec![jump_back()], vec![1, 2], false),
            (vec![jump_back()], vec![0, 2], false),
            (vec![jump_back()], vec![0, 3], false),
            (vec![insn(Class::Control, Flow::Return)], vec![], false),
        ]);
        let (loops, outside) = shapes(&Image::default(), &cfg, &[lone(0, vec![0, 1, 2])], &Spills::default());
        assert_eq!(loops[0].branches, [0, 1]);
        assert_eq!((loops[0].exits.as_slice(), loops[0].latches), ([2].as_slice(), 1));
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
