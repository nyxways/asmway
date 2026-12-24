//! Blocks of a decoded function.

use crate::model::{Block, Cfg, Flow, Insn};

/// `entry` is the address the function starts at. `insns` are sorted by address.
#[must_use]
pub fn build(entry: u64, insns: Vec<Insn>) -> Cfg {
    let count = insns.len();
    let index_of = |address: u64| insns.binary_search_by_key(&address, |i| i.address).ok();
    let adjacent = |at: usize| {
        let next = insns.get(at.saturating_add(1));
        insns.get(at).zip(next).is_some_and(|(a, b)| a.address.checked_add(u64::from(a.len)) == Some(b.address))
    };
    // The instruction that holds the entry: a block starts there only when the entry is its first byte.
    let entry_insn = insns.partition_point(|i| i.address <= entry).saturating_sub(1);

    let mut leader = vec![false; count];
    mark(&mut leader, 0);
    if index_of(entry).is_some() {
        mark(&mut leader, entry_insn);
    }
    for (at, insn) in insns.iter().enumerate() {
        let targets: &[u64] = match &insn.flow {
            Flow::Jump(to) | Flow::Branch(to) => std::slice::from_ref(to),
            Flow::Switch(to) => to,
            _ => &[],
        };
        for target in targets.iter().filter_map(|&t| index_of(t)) {
            mark(&mut leader, target);
        }
        if !matches!(insn.flow, Flow::Next | Flow::Call(_)) || !adjacent(at) {
            mark(&mut leader, at.saturating_add(1));
        }
    }

    // Blocks are first numbered by address, then the one with the entry moves to the front.
    let starts: Vec<usize> = leader.iter().enumerate().filter_map(|(at, &is)| is.then_some(at)).collect();
    let by_address = |insn: usize| starts.partition_point(|&s| s <= insn).saturating_sub(1);
    let first_block = by_address(entry_insn);
    let number = |k: usize| match k.cmp(&first_block) {
        std::cmp::Ordering::Less => k.saturating_add(1),
        std::cmp::Ordering::Equal => 0,
        std::cmp::Ordering::Greater => k,
    };
    let block_at = |address: u64| index_of(address).map(|at| number(by_address(at)));

    let order = (!starts.is_empty()).then_some(first_block).into_iter();
    let order = order.chain((0..starts.len()).filter(|&k| k != first_block));
    let mut blocks = Vec::with_capacity(starts.len());
    // Ends from which control goes to code that is not among the blocks, and ends in a panic or an abort.
    let mut leaving = Vec::new();
    let mut stopping = Vec::new();
    // The last block that listed each block as a successor.
    let mut listed = vec![usize::MAX; starts.len()];
    for (block, k) in order.enumerate() {
        let first = starts.get(k).copied().unwrap_or(count);
        let end = starts.get(k.saturating_add(1)).copied().unwrap_or(count);
        let last = end.saturating_sub(1);
        let fall = adjacent(last).then(|| number(by_address(end)));
        let (to, leaves): (Vec<Option<usize>>, bool) = match insns.get(last).map(|i| &i.flow) {
            Some(Flow::Next | Flow::Call(_)) => (vec![fall], fall.is_none()),
            Some(Flow::TailBranch(_)) => (vec![fall], true),
            Some(Flow::Jump(target)) => {
                let target = block_at(*target);
                (vec![target], target.is_none())
            }
            Some(Flow::Branch(target)) => {
                let target = block_at(*target);
                (vec![fall, target], fall.is_none() || target.is_none())
            }
            Some(Flow::Switch(targets)) => {
                let to: Vec<_> = targets.iter().map(|&t| block_at(t)).collect();
                let leaves = to.is_empty() || to.contains(&None);
                (to, leaves)
            }
            Some(Flow::Return | Flow::TailCall(_)) => (Vec::new(), true),
            Some(Flow::Stop | Flow::LastCall(_)) => {
                stopping.push(block);
                (Vec::new(), false)
            }
            None => (Vec::new(), true),
        };
        if leaves {
            leaving.push(block);
        }
        let mut next = Vec::new();
        for to in to.into_iter().flatten() {
            if let Some(by) = listed.get_mut(to)
                && *by != block
            {
                *by = block;
                next.push(to);
            }
        }
        blocks.push(Block { first, end, next, before: Vec::new(), never_returns: false });
    }

    let edges: Vec<(usize, usize)> =
        blocks.iter().enumerate().flat_map(|(from, b)| b.next.iter().map(move |&to| (from, to))).collect();
    for (from, to) in edges {
        if let Some(block) = blocks.get_mut(to) {
            block.before.push(from);
        }
    }

    // A block returns when it can reach an end that leaves, or a place from which no panic can be reached
    // (an endless loop). A loop whose only way out is a panic does not return.
    let can_stop = reaching(&blocks, stopping);
    leaving.extend(can_stop.iter().enumerate().filter_map(|(block, &can)| (!can).then_some(block)));
    let returns = reaching(&blocks, leaving);
    for (block, returns) in blocks.iter_mut().zip(returns) {
        block.never_returns = !returns;
    }
    Cfg { insns, blocks }
}

fn mark(set: &mut [bool], at: usize) {
    if let Some(slot) = set.get_mut(at) {
        *slot = true;
    }
}

/// For each block, whether a path leads from it to one of `targets`.
fn reaching(blocks: &[Block], targets: Vec<usize>) -> Vec<bool> {
    let mut found = vec![false; blocks.len()];
    let mut work = targets;
    while let Some(at) = work.pop() {
        if let (Some(seen), Some(block)) = (found.get_mut(at), blocks.get(at))
            && !*seen
        {
            *seen = true;
            work.extend_from_slice(&block.before);
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Class, Facts, RegSet, VecSet};

    fn insn(address: u64, flow: Flow) -> Insn {
        let facts = Facts {
            class: Class::Other,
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
        Insn { address, len: 1, flow, facts }
    }

    fn nexts(cfg: &Cfg) -> Vec<Vec<usize>> {
        cfg.blocks.iter().map(|b| b.next.clone()).collect()
    }

    fn never(cfg: &Cfg) -> Vec<bool> {
        cfg.blocks.iter().map(|b| b.never_returns).collect()
    }

    #[test]
    fn empty_input_is_an_empty_cfg() {
        assert_eq!(build(0x10, Vec::new()), Cfg::default());
    }

    #[test]
    fn calls_do_not_end_a_block() {
        let cfg = build(0, vec![insn(0, Flow::Call(None)), insn(1, Flow::Next), insn(2, Flow::Return)]);
        assert_eq!(cfg.blocks.len(), 1);
        assert_eq!((cfg.blocks[0].first, cfg.blocks[0].end), (0, 3));
        assert_eq!(never(&cfg), [false]);
    }

    #[test]
    fn fall_through_is_first_and_a_panic_block_never_returns() {
        let cfg = build(0, vec![insn(0, Flow::Branch(2)), insn(1, Flow::Return), insn(2, Flow::LastCall(None))]);
        assert_eq!(nexts(&cfg), [vec![1, 2], vec![], vec![]]);
        assert_eq!(cfg.blocks[2].before, [0]);
        assert_eq!(never(&cfg), [false, false, true]);
    }

    #[test]
    fn the_entry_is_block_zero_and_the_rest_follow_by_address() {
        let cfg = build(1, vec![insn(0, Flow::Return), insn(1, Flow::Jump(2)), insn(2, Flow::Jump(0))]);
        let firsts: Vec<usize> = cfg.blocks.iter().map(|b| b.first).collect();
        assert_eq!(firsts, [1, 0, 2]);
        assert_eq!(nexts(&cfg), [vec![2], vec![], vec![1]]);
    }

    #[test]
    fn a_gap_ends_a_block_without_a_successor() {
        let cfg = build(0, vec![insn(0, Flow::Next), insn(8, Flow::Stop)]);
        assert_eq!(nexts(&cfg), [Vec::<usize>::new(), vec![]]);
        assert_eq!(never(&cfg), [false, true]);
    }

    #[test]
    fn targets_that_are_no_instruction_are_ignored_and_successors_are_listed_once() {
        let cfg = build(0, vec![insn(0, Flow::Switch(vec![1, 99, 1])), insn(1, Flow::Stop)]);
        assert_eq!(nexts(&cfg), [vec![1], vec![]]);
        assert_eq!(never(&cfg), [false, true]);
        let cfg = build(0, vec![insn(0, Flow::Branch(1)), insn(1, Flow::Return)]);
        assert_eq!(nexts(&cfg), [vec![1], vec![]]);
    }

    #[test]
    fn an_endless_loop_is_no_panic() {
        let cfg = build(0, vec![insn(0, Flow::Branch(2)), insn(1, Flow::Jump(1)), insn(2, Flow::Stop)]);
        assert_eq!(never(&cfg), [false, false, true]);
    }

    #[test]
    fn a_loop_that_only_leaves_into_a_panic_never_returns() {
        let cfg = build(0, vec![insn(0, Flow::Next), insn(1, Flow::Branch(1)), insn(2, Flow::Stop)]);
        assert_eq!(never(&cfg), [true, true, true]);
    }
}
