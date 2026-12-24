//! What each loop does, and what is done outside the loops.

use std::collections::{BTreeMap, BTreeSet};

use crate::model::{
    Arch, Block, Callee, Cfg, Check, CheckKind, Class, Facts, Flow, Image, Insn, Loop, Mem, Reg, RegSet, Shape, Spills,
    VecSet,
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
    let mut exits = Vec::new();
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
            // `Move` and `IntAdd` are the loop's own as much as its work, but for a count that is kept in memory.
            let call = matches!(insn.flow, Flow::Call(_));
            let counts = facts.class == Class::IntAdd
                && facts.mem.is_some_and(|mem| mem.write)
                && !spills.stores.contains(&index);
            let works = counts || !matches!(facts.class, Class::Move | Class::Control | Class::IntAdd | Class::Nothing);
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
            // WebAssembly has locals for what stays in registers, so its frame holds variables of the source.
            let own = image.arch != Arch::Wasm && !spills.shared.contains(&index);
            let stack = own && (mem.base == Some(Reg::SP) || (framed && mem.base == Some(Reg::BP)));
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
                shape.exits.push(address);
                exits.push(block);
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
        let mut holds_loops = false;
        for &block in one.blocks.iter().filter(|block| own.binary_search(block).is_err()) {
            let Some(here) = cfg.blocks.get(block).filter(|here| !here.never_returns) else { continue };
            holds_loops = true;
            if let Some(address) = exit(cfg, one, here) {
                shape.exits.push(address);
                exits.push(block);
            }
        }
        shape.exits.sort_unstable();
        let ends = latches(cfg, one, own, &written, &exits);
        let early: Vec<u64> = exits
            .iter()
            .filter(|at| !ends.contains(at))
            .filter_map(|&at| last_insn(cfg, cfg.blocks.get(at)?).map(|last| last.address))
            .collect();
        // Where no end was found, one of these is it.
        shape.early_passed = most_passed(cfg, one, &early).saturating_sub(u32::from(ends.is_empty()));
        shape.divisions_passed = most_passed(cfg, one, &shape.divisions);
        shape.float_divisions_passed = most_passed(cfg, one, &shape.float_divisions);
        shape.branches_passed = most_passed(cfg, one, &shape.branches);
        shape.shuffles_passed = most_passed(cfg, one, &shape.shuffles);
        shape.conversions_passed = most_passed(cfg, one, &shape.conversions);
        shape.stride = stride(&accesses);
        shape.common_step = turn.iter().flat_map(Turn::steps).fold(0, |all, by| common(all, by.unsigned_abs()));
        // WHY: compilers unroll innermost loops. Side by side places of a loop that holds others are fields.
        if !holds_loops {
            shape.copies = copies(&accesses, &shape, &work);
        }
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

/// Those of the exit blocks `exits` that choose between another turn and the one end of the loop.
fn latches(cfg: &Cfg, around: &Loop, own: &[usize], written: &[u32; 64], exits: &[usize]) -> Vec<usize> {
    let (mut round, others): (Vec<usize>, Vec<usize>) =
        exits.iter().copied().partition(|&at| cfg.blocks.get(at).is_some_and(|block| goes_round(cfg, around, block)));
    // WHY: each exit is followed through the loop, which costs too much in a huge one.
    if round.is_empty() && around.blocks.len() <= TURN_BLOCKS {
        return one_each_turn(cfg, around, exits);
    }
    let again = |&early: &usize| round.iter().any(|&latch| asked_again(cfg, around, own, written, early, latch));
    let repeated: Vec<usize> = others.into_iter().filter(again).collect();
    round.extend(repeated);
    round
}

/// Where a loop has no test that goes straight round: the most exits to one place of which every turn passes exactly
/// one. They are one test of the end, written once for each way through the body.
fn one_each_turn(cfg: &Cfg, around: &Loop, exits: &[usize]) -> Vec<usize> {
    let mut places: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for &at in exits {
        if let Some(to) = destination(cfg, around, at) {
            places.entry(to).or_default().push(at);
        }
    }
    let one = |group: &Vec<usize>| {
        group.len() > 1
            && group.iter().all(|&from| {
                let after = reached(cfg, around, from, &[]);
                group.iter().all(|&other| other == from || !after.contains(&other))
            })
            && !reached(cfg, around, around.header, group).contains(&around.header)
    };
    places.into_values().filter(one).max_by_key(|group| group.len()).unwrap_or_default()
}

/// The blocks of the loop that one turn can get to after `from`, without going on from the header or a `barred` one.
fn reached(cfg: &Cfg, around: &Loop, from: usize, barred: &[usize]) -> BTreeSet<usize> {
    let mut found = BTreeSet::new();
    let mut work = vec![from];
    while let Some(at) = work.pop() {
        for &next in cfg.blocks.get(at).map_or(&[][..], |block| block.next.as_slice()) {
            if around.blocks.binary_search(&next).is_ok()
                && found.insert(next)
                && next != around.header
                && !barred.contains(&next)
            {
                work.push(next);
            }
        }
    }
    found
}

/// The one place outside the loop that the block leaves to, past jumps that do nothing else.
fn destination(cfg: &Cfg, around: &Loop, at: usize) -> Option<usize> {
    let mut found = None;
    for &next in &cfg.blocks.get(at)?.next {
        if around.blocks.binary_search(&next).is_ok() || never_returns(cfg, next) {
            continue;
        }
        let mut to = next;
        for _ in 0..PREHEADER_PATH {
            let idle = cfg
                .insns_of(to)
                .iter()
                .all(|insn| matches!(insn.flow, Flow::Jump(_)) || insn.facts.class == Class::Nothing);
            match cfg.blocks.get(to).map(|block| block.next.as_slice()) {
                Some(&[one]) if idle => to = one,
                _ => break,
            }
        }
        if found.is_some_and(|other| other != to) {
            return None;
        }
        found = Some(to);
    }
    found
}

/// Whether the latch asks what the exit before it asked: the end of an inclusive range is tested for the element and
/// again for the next one. Both leave to one place, nothing but counting is between them, and both hold the same
/// counter, or what is made of it, against the same bound.
fn asked_again(cfg: &Cfg, around: &Loop, own: &[usize], written: &[u32; 64], early: usize, latch: usize) -> bool {
    let stays = |&&next: &&usize| around.blocks.binary_search(&next).is_ok() && !never_returns(cfg, next);
    let follows = cfg.blocks.get(early).is_some_and(|block| block.next.iter().filter(stays).eq([&latch]))
        && cfg.blocks.get(latch).is_some_and(|block| block.before == [early]);
    let to = destination(cfg, around, early);
    if !follows || to.is_none() || to != destination(cfg, around, latch) {
        return false;
    }
    let counting = cfg.insns_of(latch).iter().all(|insn| {
        let simple =
            matches!(insn.facts.class, Class::Move | Class::IntAdd | Class::Compare | Class::Control | Class::Nothing);
        // A bound or a base that has no register of its own is loaded again.
        let memory = insn.facts.mem.is_none_or(|mem| !mem.write && insn.facts.class == Class::Move);
        simple && memory && !matches!(insn.flow, Flow::Call(_))
    });
    if !counting || around.blocks.len() > TURN_BLOCKS {
        return false;
    }
    // The next element is often made at the start of the turn, so the registers are followed from there.
    let mut way = before_in_turn(cfg, around, own, early);
    way.extend([early, latch]);
    // For each register, the registers at the start of the turn that its value is made of. None: not known.
    let mut made: [u64; 64] = std::array::from_fn(|number| 1 << number);
    let fixed =
        |from: u64| from != 0 && (0..64).map(Reg).all(|reg| !RegSet(from).has(reg) || count_of(written, reg) == 0);
    let mut tests = Vec::new();
    let mut previous = None;
    for block in way {
        // Between the two, only some turns may write a register.
        let between = previous.map_or_else(BTreeSet::new, |from| reached(cfg, around, from, &[block]));
        let aside = between.into_iter().filter(|&at| at != block && at != around.header);
        let lost = aside.flat_map(|at| cfg.insns_of(at)).fold(RegSet::default(), |all, i| all.union(i.facts.writes));
        for (_, from) in (0..64).map(Reg).zip(made.iter_mut()).filter(|&(reg, _)| lost.has(reg)) {
            *from = 0;
        }
        previous = Some(block);
        let mut test = None;
        for insn in cfg.insns_of(block) {
            let facts = &insn.facts;
            let read: Vec<u64> =
                (0..64).map(Reg).zip(made).filter(|&(reg, _)| facts.reads.has(reg)).map(|(_, from)| from).collect();
            if facts.class == Class::Compare {
                // The bound first, then the counter.
                test = match *read.as_slice() {
                    [a, b] if facts.mem.is_none() && fixed(a) && !fixed(b) => Some((a, b)),
                    [a, b] if facts.mem.is_none() && fixed(b) && !fixed(a) => Some((b, a)),
                    _ => None,
                };
            }
            let known = facts.mem.is_none() && !matches!(insn.flow, Flow::Call(_));
            let from = if known && !read.contains(&0) { read.iter().fold(0, |all, from| all | from) } else { 0 };
            for (reg, slot) in (0..64).map(Reg).zip(made.iter_mut()) {
                if facts.writes.has(reg) {
                    *slot = from;
                }
            }
        }
        tests.push(test);
    }
    // A counter that the latch copies from another register is that one at the start of the next turn.
    let source = |counter: u64| {
        let once = (0..64).map(Reg).all(|reg| !RegSet(counter).has(reg) || count_of(written, reg) == 1);
        let mut copied = counter;
        for insn in cfg.insns_of(latch) {
            let facts = &insn.facts;
            if facts.writes.0 == counter && once {
                let copies = facts.class == Class::Move && facts.mem.is_none() && facts.reads.0.is_power_of_two();
                copied = if copies { facts.reads.0 } else { counter };
            } else if facts.writes.0 & copied != 0 {
                copied = counter;
            }
        }
        copied
    };
    matches!(tests.as_slice(), &[.., Some((bound, first)), Some((same, second))]
        if bound == same && first != 0 && (first & !second == 0 || source(first) & !second == 0))
}

/// The blocks of the loop, in no inner one, that every turn passes before `at`, in that order.
fn before_in_turn(cfg: &Cfg, around: &Loop, own: &[usize], at: usize) -> Vec<usize> {
    if at == around.header {
        return Vec::new();
    }
    let mut found: Vec<(usize, usize)> = own
        .iter()
        .filter(|&&block| block != at && block != around.header)
        .filter_map(|&block| {
            // What is reached without going on from a block grows with the way to it.
            let without = reached(cfg, around, around.header, &[block]);
            (!without.contains(&at)).then_some((without.len(), block))
        })
        .collect();
    found.sort_unstable();
    [around.header].into_iter().chain(found.into_iter().map(|(_, block)| block)).collect()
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
        && !block.next.iter().any(|&next| next != around.header && enters_inner(cfg, around, own, next))
        && !guards_inner(cfg, around, own, block);
    chooses.then_some(last.address)
}

/// Whether one way of the block goes on into an inner loop, through blocks that other paths share, and another way
/// cannot get there in this turn: the branch decides whether that loop runs.
fn guards_inner(cfg: &Cfg, around: &Loop, own: &[usize], block: &Block) -> bool {
    let entry = |mut at: usize| -> Option<usize> {
        for _ in 0..PREHEADER_PATH {
            if at == around.header || around.blocks.binary_search(&at).is_err() || never_returns(cfg, at) {
                return None;
            }
            if own.binary_search(&at).is_err() {
                return Some(at);
            }
            match cfg.blocks.get(at)?.next.as_slice() {
                &[next] => at = next,
                _ => return None,
            }
        }
        None
    };
    around.blocks.len() <= TURN_BLOCKS
        && block.next.iter().any(|&into| {
            entry(into).is_some_and(|inner| {
                block.next.iter().any(|&other| {
                    other != inner
                        && (other == around.header
                            || (other != into && !reached(cfg, around, other, &[]).contains(&inner)))
                })
            })
        })
}

/// The most of the instructions at these addresses that are on one way through the loop, from the header until it comes
/// back to it or leaves.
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
    /// The vector registers that the instruction reads.
    from: VecSet,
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
        // WHY: a slot of the frame stays where it is; an index moves through an array there.
        let indexed = by.is_some();
        let by = turn.zip(sum).filter(|_| base != Some(Reg::SP) || indexed).and_then(|(turn, sum)| turn.grows(sum));
        let alike = Alike { parts, size, read, write, class: facts.class };
        let from = facts.vectors_read;
        let disp = sum.map_or(disp, |sum| sum.constant);
        let by = by.map(i64::unsigned_abs);
        let second = pair.then(|| disp.wrapping_add(size.into()));
        [Some(disp), second].into_iter().flatten().map(move |disp| Self { alike: alike.clone(), disp, by, from })
    }

    fn on_stack(&self) -> bool {
        self.by.is_none_or(|by| by == 0) && self.alike.parts.iter().any(|&(reg, _)| reg == Reg::SP)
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

fn common(a: u64, b: u64) -> u64 {
    match a.checked_rem(b) {
        None => a,
        Some(rest) => common(b, rest),
    }
}

/// How many times the body is there.
fn copies(accesses: &[Access], shape: &Shape, work: &BTreeMap<(Class, u16), u32>) -> u32 {
    if let Some(stores) = filled(accesses, shape, work) {
        return stores;
    }
    let &Shape { stride, any_step, common_step, .. } = shape;
    // WHY: a counter that steps by 1, or an output that gets on by 3 where the copies would be 4, shows that the body
    // is not there that often.
    let fits = |copies: u32| common_step.checked_rem(copies.into()) == Some(0);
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
    // A choice is made in each copy, so fewer of them belong to the ways through one.
    let choices = u32::try_from(shape.branches.len()).unwrap_or(u32::MAX);
    let worked = |copies: u32| {
        fits(copies)
            && (choices == 0 || choices >= copies)
            && most.is_none_or(|most| most >= copies && least.is_some_and(|least| least >= copies))
    };
    let mut found: BTreeMap<u32, u32> = BTreeMap::new();
    for disps in groups.values() {
        let Ok(members) = u32::try_from(disps.len()) else { continue };
        let copies = match stride {
            Some(stride) => {
                let arrays = arrays(disps, stride);
                // An element can have several fields, so that there are fewer copies than places.
                let fewest = arrays.iter().map(BTreeSet::len).min().and_then(|fewest| u32::try_from(fewest).ok());
                (2..=fewest.unwrap_or(0)).rev().find(|&copies| {
                    let single = || arrays.iter().all(|array| u32::try_from(array.len()) == Ok(copies));
                    // With fields, no operation is there more often than there are copies: else it is unknown what
                    // repeats.
                    arrays.iter().all(|array| repeats(array, stride, copies))
                        && worked(copies)
                        && (single() || apart == Some(copies))
                })
            }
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

/// The copies of a loop that does nothing but fill memory with one vector: it has no work to count, so they are its
/// stores, side by side over the whole stride. Stores of different widths or values can be fields of one element.
fn filled(accesses: &[Access], shape: &Shape, work: &BTreeMap<(Class, u16), u32>) -> Option<u32> {
    let first = accesses.first()?;
    // The loop's own compare is the one thing that may be left.
    let idle = work.iter().all(|(&(class, _), &count)| class == Class::Compare && count == 1);
    let alike = |one: &Access| one.alike == first.alike && one.from == first.from;
    let stores = first.alike.write && !first.alike.read && first.from.0 != 0;
    if !idle || !stores || first.alike.size != u16::from(shape.packed) || !accesses.iter().all(alike) {
        return None;
    }
    let disps: BTreeSet<i64> = accesses.iter().map(|access| access.disp).collect();
    let size = u64::from(first.alike.size);
    let side_by_side = disps.iter().zip(disps.iter().skip(1)).all(|(low, high)| high.abs_diff(*low) == size);
    let count = u32::try_from(disps.len()).ok().filter(|&count| count > 1)?;
    let fills = shape.stride == size.checked_mul(count.into());
    (side_by_side && fills && disps.len() == accesses.len() && shape.common_step.checked_rem(count.into()) == Some(0))
        .then_some(count)
}

/// The places of each array. The copies of one access are less than a stride apart, so places further apart are of
/// other data, such as several arrays in the frame that one index goes through.
fn arrays(disps: &BTreeSet<i64>, stride: u64) -> Vec<BTreeSet<i64>> {
    let mut found: Vec<BTreeSet<i64>> = Vec::new();
    for &disp in disps {
        match found.last_mut() {
            Some(array) if array.last().is_some_and(|&low| disp.abs_diff(low) < stride) => {
                array.insert(disp);
            }
            _ => found.push(BTreeSet::from([disp])),
        }
    }
    found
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
    use crate::model::{FrameAddress, Sum};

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
    fn counts_kept_in_memory_are_work_of_each_copy() {
        let copies_of = |in_memory| {
            let mut body = Vec::new();
            for disp in 0..4 {
                let mut load = access(Class::Move, R10, disp, false);
                load.facts.writes.add(RCX);
                let mut count = access(Class::IntAdd, Reg(5), 0, true);
                count.facts.mem = count.facts.mem.map(|mem| Mem { index: Some(RCX), read: true, ..mem });
                body.extend([load, if in_memory { count } else { add(Reg(6), 4) }]);
            }
            body.extend([add(R10, 4), plain(Class::Compare), jump_back()]);
            let cfg = cfg(vec![(body, vec![0, 1], false), out()]);
            shapes(&Image::default(), &cfg, &[lone(0, vec![0])], &Spills::default()).0[0].copies
        };
        assert_eq!((copies_of(true), copies_of(false)), (4, 1));
    }

    #[test]
    fn one_choice_in_a_turn_is_not_of_two_copies() {
        let copies_of = |choice: Vec<usize>| {
            let step = |disp| [access(Class::Move, R10, disp, false), plain(Class::Compare)];
            let cfg = cfg(vec![
                (step(0).into_iter().chain(step(4)).chain([jump_back()]).collect(), choice, false),
                (vec![plain(Class::Move)], vec![2], false),
                (vec![add(R10, 8), jump_back()], vec![0, 3], false),
                out(),
            ]);
            shapes(&Image::default(), &cfg, &[lone(0, vec![0, 1, 2])], &Spills::default()).0[0].copies
        };
        assert_eq!((copies_of(vec![1]), copies_of(vec![1, 2])), (2, 1));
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
        assert_eq!((loops[0].exits.as_slice(), loops[0].early_exits()), ([0, 2, 3].as_slice(), 1));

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
    fn what_stands_on_two_ways_of_a_turn_is_passed_once() {
        // Each way from the header divides and leaves by the same test.
        let way = || (vec![plain(Class::IntDiv), jump_back()], vec![3, 4], false);
        let cfg = cfg(vec![
            (vec![jump_back()], vec![1, 2], false),
            way(),
            way(),
            (vec![jump_back()], vec![0, 4], false),
            out(),
        ]);
        let (loops, _) = shapes(&Image::default(), &cfg, &[lone(0, (0..4).collect())], &Spills::default());
        assert_eq!((loops[0].exits.len(), loops[0].early_exits()), (3, 1));
        assert_eq!((loops[0].divisions.len(), loops[0].divisions_passed), (2, 1));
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
        assert_eq!((loops[0].exits.as_slice(), loops[0].early_exits()), ([2].as_slice(), 0));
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

    /// `cmp a, b` and a branch to the second successor.
    fn test_of(a: u8, b: u8) -> Vec<Insn> {
        vec![compare(a, b), jump_back()]
    }

    fn early_of(blocks: Vec<(Vec<Insn>, Vec<usize>, bool)>, body: Vec<usize>) -> usize {
        let (loops, _) = shapes(&Image::default(), &cfg(blocks), &[lone(0, body)], &Spills::default());
        loops[0].early_exits()
    }

    fn out() -> (Vec<Insn>, Vec<usize>, bool) {
        (vec![insn(Class::Control, Flow::Return)], vec![], false)
    }

    #[test]
    fn an_end_asked_on_each_way_through_the_body_is_one_end() {
        // Two ways from the header, each with a test of the end; then a break, past work or not; then the way back.
        let body = |after_break: usize| {
            vec![
                (vec![jump_back()], vec![1, 2], false),
                (vec![jump_back()], vec![3, 5], false),
                (vec![jump_back()], vec![3, 5], false),
                (vec![jump_back()], vec![4, after_break], false),
                (vec![plain(Class::Move), insn(Class::Control, Flow::Jump(0))], vec![0], false),
                out(),
                (vec![access(Class::Move, RCX, 0, true)], vec![5], false),
            ]
        };
        assert_eq!(early_of(body(6), (0..5).collect()), 1);
        // With a break to the same place no end is told apart. A turn still asks the end on one of its two ways.
        assert_eq!(early_of(body(5), (0..5).collect()), 1);
    }

    #[test]
    fn a_test_and_a_break_on_one_turn_stay_two() {
        let blocks = vec![
            (vec![jump_back()], vec![1, 3], false),
            (vec![jump_back()], vec![2, 3], false),
            (vec![plain(Class::Move), insn(Class::Control, Flow::Jump(0))], vec![0], false),
            out(),
        ];
        assert_eq!(early_of(blocks, (0..3).collect()), 1);
    }

    #[test]
    fn the_end_of_a_range_asked_again_for_the_next_element_is_one_end() {
        // rcx is the counter, r10 is made of it, r8 is the bound.
        let copy = || {
            let mut one = plain(Class::Move);
            one.facts.reads.add(RCX);
            one.facts.writes.add(R10);
            one
        };
        let step = || {
            let mut one = add(RCX, 1);
            one.facts.reads.add(RCX);
            one
        };
        let of = |first: u8, between: Vec<Insn>, bound: u8| {
            let mut early = vec![copy()];
            early.extend(test_of(first, 8));
            let mut latch = between;
            latch.extend([step(), compare(10, bound), jump_back()]);
            early_of(vec![(early, vec![1, 2], false), (latch, vec![0, 2], false), out()], vec![0, 1])
        };
        assert_eq!(of(10, vec![], 8), 0);
        assert_eq!(of(1, vec![copy()], 8), 0);
        // Another value, another bound, or work between the two.
        assert_eq!(of(11, vec![], 8), 1);
        assert_eq!(of(10, vec![], 9), 1);
        assert_eq!(of(10, vec![access(Class::Move, R10, 0, true)], 8), 1);
        // A load in between is no work.
        assert_eq!(of(10, vec![access(Class::Move, R10, 0, false)], 8), 0);
    }

    #[test]
    fn a_counter_that_two_registers_hold_is_one() {
        // r10 steps, and rcx takes it over at the end of the turn.
        let of = |last: Vec<Insn>| {
            let mut step = add(R10, 1);
            step.facts.reads.add(R10);
            let mut early = vec![step];
            early.extend(test_of(1, 8));
            let mut latch = last;
            latch.extend([compare(10, 8), jump_back()]);
            early_of(vec![(early, vec![1, 2], false), (latch, vec![0, 2], false), out()], vec![0, 1])
        };
        let copy = |from: Reg| {
            let mut one = plain(Class::Move);
            one.facts.reads.add(from);
            one.facts.writes.add(RCX);
            one
        };
        assert_eq!(of(vec![copy(R10)]), 0);
        assert_eq!(of(vec![copy(Reg(11))]), 1);
        assert_eq!(of(vec![copy(R10), copy(R10)]), 1);
    }

    /// rcx is the counter, r8 the bound, and r10, which one way uses for something else, a copy of rcx.
    fn next_after_ways() -> usize {
        let copy = || {
            let mut one = plain(Class::Move);
            one.facts.reads.add(RCX);
            one.facts.writes.add(R10);
            one
        };
        let mut early = vec![copy()];
        early.extend(test_of(10, 8));
        let mut step = add(RCX, 1);
        step.facts.reads.add(RCX);
        let blocks = vec![
            (vec![jump_back()], vec![1, 2], false),
            (vec![add(R10, 1)], vec![2], false),
            (early, vec![3, 4], false),
            (vec![step, compare(1, 8), jump_back()], vec![0, 4], false),
            out(),
        ];
        early_of(blocks, (0..4).collect())
    }

    #[test]
    fn the_next_element_made_at_the_start_of_the_turn_is_the_counter() {
        // rcx is the counter, r10 the one after it, r8 the bound.
        let next = |clobber: bool| {
            let mut one = add(R10, 1);
            one.facts.reads = RegSet::default();
            one.facts.reads.add(RCX);
            let side = if clobber { vec![add(R10, 1)] } else { vec![plain(Class::Logic)] };
            let mut take = plain(Class::Move);
            take.facts.reads.add(R10);
            take.facts.writes.add(RCX);
            let blocks = vec![
                (vec![one, jump_back()], vec![1, 2], false),
                (side, vec![2], false),
                (test_of(1, 8), vec![3, 4], false),
                (vec![compare(10, 8), take, jump_back()], vec![0, 4], false),
                out(),
            ];
            early_of(blocks, (0..4).collect())
        };
        assert_eq!(next(false), 0);
        // One way through the body makes it something else.
        assert_eq!(next(true), 1);
        // Made again after the ways meet, it is known.
        assert_eq!(next_after_ways(), 0);
    }

    #[test]
    fn a_loop_that_holds_a_loop_is_not_unrolled() {
        let body = vec![access(Class::Move, R10, 0, false), plain(Class::Logic), access(Class::Move, R10, 4, false)];
        let cfg = cfg(vec![
            (body, vec![1], false),
            (vec![jump_back()], vec![1, 2], false),
            (vec![plain(Class::Logic), add(R10, 8), jump_back()], vec![0, 3], false),
            out(),
        ]);
        let loops = [lone(0, vec![0, 1, 2]), Loop { parent: Some(0), ..lone(1, vec![1]) }];
        let (shapes, _) = shapes(&Image::default(), &cfg, &loops, &Spills::default());
        assert_eq!((shapes[0].stride, shapes[0].copies), (Some(8), 1));
    }

    #[test]
    fn the_copies_of_a_fill_are_its_stores() {
        let store = |disp, from| {
            let mut one = access(Class::Move, R10, disp, true);
            one.facts.mem = one.facts.mem.map(|mem| Mem { size: 32, ..mem });
            one.facts.packed = 32;
            one.facts.vectors_read.add(from);
            one
        };
        let copies_of = |stores: Vec<Insn>, step| {
            let mut body = stores;
            body.extend([add(R10, step), plain(Class::Compare), jump_back()]);
            let cfg = cfg(vec![(body, vec![0, 1], false), out()]);
            shapes(&Image::default(), &cfg, &[lone(0, vec![0])], &Spills::default()).0[0].copies
        };
        assert_eq!(copies_of(vec![store(0, 1), store(32, 1), store(64, 1), store(96, 1)], 128), 4);
        // Two values, a gap, one store.
        assert_eq!(copies_of(vec![store(0, 1), store(32, 2)], 64), 1);
        assert_eq!(copies_of(vec![store(0, 1), store(64, 1)], 128), 1);
        assert_eq!(copies_of(vec![store(0, 1)], 32), 1);
    }

    #[test]
    fn an_index_moves_through_an_array_on_the_stack() {
        let mut load = access(Class::Move, Reg::SP, 64, false);
        load.facts.mem = load.facts.mem.map(|mem| Mem { index: Some(R10), scale: 4, ..mem });
        let cfg = cfg(vec![(vec![load, add(R10, 1), jump_back()], vec![0, 1], false), out()]);
        let (loops, _) = shapes(&Image::default(), &cfg, &[lone(0, vec![0])], &Spills::default());
        assert_eq!(loops[0].stride, Some(4));
    }

    #[test]
    fn arrays_on_the_stack_that_one_index_goes_through_are_apart() {
        let copies_of = |disps: &[i64], step| {
            let mut body: Vec<Insn> = disps
                .iter()
                .map(|&disp| {
                    let mut load = access(Class::IntMul, Reg::SP, disp, false);
                    load.facts.mem = load.facts.mem.map(|mem| Mem { index: Some(R10), scale: 4, ..mem });
                    load
                })
                .collect();
            body.extend([add(R10, step), plain(Class::Compare), jump_back()]);
            let cfg = cfg(vec![(body, vec![0, 1], false), out()]);
            shapes(&Image::default(), &cfg, &[lone(0, vec![0])], &Spills::default()).0[0].copies
        };
        assert_eq!(copies_of(&[48, 52, 1072, 1076, 2096, 2100], 2), 2);
        // One element of each array in a turn.
        assert_eq!(copies_of(&[48, 1072, 2096], 1), 1);
        // One array is read once: what repeats is not known.
        assert_eq!(copies_of(&[48, 52, 1072], 2), 1);
    }

    #[test]
    fn a_guard_before_a_block_that_other_paths_share_is_no_branch() {
        // 0 chooses the way to 1 or 2; 1 skips the inner loop or goes to 3, which 2 goes to as well.
        let cfg = cfg(vec![
            (vec![jump_back()], vec![1, 2], false),
            (vec![jump_back()], vec![3, 5], false),
            (vec![plain(Class::Move)], vec![3], false),
            (vec![plain(Class::Move)], vec![4], false),
            (vec![jump_back()], vec![4, 5], false),
            (vec![jump_back()], vec![0, 6], false),
            out(),
        ]);
        let loops = [lone(0, (0..6).collect()), Loop { parent: Some(0), ..lone(4, vec![4]) }];
        let (shapes, _) = shapes(&Image::default(), &cfg, &loops, &Spills::default());
        assert_eq!(shapes[0].branches, [0]);
    }
}
