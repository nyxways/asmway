//! The blocks of a function as nested loops and branches.

use crate::model::{Cfg, Flow, Loop};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Node {
    /// The instructions of the block. What its last one decides is said by the node after it.
    Block(usize),
    /// An index into the loops. `body` runs again and again until a `Leave`, a `Goto` out of it, or a `Return`.
    Loop { index: usize, body: Vec<Node> },
    /// The branch at the end of `block`. `taken` runs when it jumps, `other` when it does not. Either can be empty.
    If { block: usize, taken: Vec<Node>, other: Vec<Node> },
    /// The branch at the end of `block` goes to code that never returns, which is left out.
    Check { block: usize },
    /// The jump table at the end of the block, with one list for each different target.
    Switch { block: usize, arms: Vec<Vec<Node>> },
    /// Out of the innermost loop, to what follows it.
    Leave,
    /// To the next turn of the innermost loop, from the middle of its body.
    Again,
    /// To a block that stands elsewhere, which then has a label.
    Goto(usize),
    /// The function returns, or ends in a tail call.
    Return,
}

/// Lists inside lists. Past this, blocks are reached by `Goto` and stand flat at the end, so that whoever walks
/// the tree can do so by recursion.
const DEEPEST: usize = 64;

/// No block, no number.
const NONE: usize = usize::MAX;

/// Every block that can be reached and returns is there once, except those a `Check` leaves out.
#[must_use]
pub fn of(cfg: &Cfg, loops: &[Loop]) -> Vec<Node> {
    if cfg.blocks.is_empty() {
        return Vec::new();
    }
    let ends: Vec<End> = (0..cfg.blocks.len()).map(|block| end_of(cfg, block)).collect();
    let plan = Plan::new(loops, ends);
    let mut tree = Tree { tasks: Vec::new(), lists: vec![Vec::new()], placed: vec![false; cfg.blocks.len()] };
    // The entry first. What the walk from it did not reach (too deep, or entered past the header of its loop)
    // follows, each part reached by `Goto`.
    for &block in &plan.all {
        if tree.free(block) {
            tree.tasks.push(Task::Place { block, follow: None, around: Around::default(), body: false });
            while let Some(task) = tree.tasks.pop() {
                tree.run(&plan, task);
            }
        }
    }
    tree.close()
}

/// The loops from `innermost` outwards that do not hold `other`.
fn apart(loops: &[Loop], innermost: usize, other: usize) -> impl Iterator<Item = usize> + '_ {
    let first = Some(innermost).filter(|&l| l < loops.len());
    // A parent stands before its loops, which also ends the walk on any input.
    let outwards = std::iter::successors(first, move |&l| loops.get(l).and_then(|f| f.parent).filter(|&p| p < l));
    outwards.take_while(move |&l| loops.get(l).is_some_and(|f| f.blocks.binary_search(&other).is_err()))
}

/// What the end of a block does. A way that is `None` leaves the function.
enum End {
    /// Nothing comes after. `true`: it returns, which has to be said.
    Stop(bool),
    Go(usize),
    /// The way that goes on; the other one never returns.
    Check(usize),
    Branch(Option<usize>, Option<usize>),
    Switch(Vec<usize>),
}

impl End {
    fn ways(&self) -> Vec<usize> {
        match self {
            Self::Stop(_) => Vec::new(),
            Self::Go(to) | Self::Check(to) => vec![*to],
            Self::Branch(taken, other) => taken.iter().chain(other).copied().collect(),
            Self::Switch(to) => to.clone(),
        }
    }
}

fn end_of(cfg: &Cfg, block: usize) -> End {
    let next: Vec<usize> = cfg
        .blocks
        .get(block)
        .map_or_else(Vec::new, |b| b.next.iter().copied().filter(|&to| to < cfg.blocks.len()).collect());
    let address = |block: usize| cfg.insns_of(block).first().map(|i| i.address);
    let never = |block: usize| cfg.blocks.get(block).is_some_and(|b| b.never_returns);
    let last = cfg.insns_of(block).last();
    match (last.map(|i| (&i.flow, i)), next.as_slice()) {
        (Some((Flow::Stop | Flow::LastCall(_), _)), []) => End::Stop(false),
        (_, []) => End::Stop(true),
        (Some((Flow::Switch(_), _)), _) => End::Switch(next.clone()),
        (Some((Flow::TailBranch(_), _)), &[fall]) => End::Branch(None, Some(fall)),
        (Some((Flow::Branch(target), insn)), &[only]) => {
            if address(only) != Some(*target) {
                End::Branch(None, Some(only))
            } else if insn.address.checked_add(u64::from(insn.len)) == Some(*target) {
                End::Go(only)
            } else {
                End::Branch(Some(only), None)
            }
        }
        (Some((Flow::Branch(target), _)), &[first, second]) => {
            let (fall, taken) = if address(first) == Some(*target) { (second, first) } else { (first, second) };
            match (never(taken), never(fall)) {
                (true, false) => End::Check(fall),
                (false, true) => End::Check(taken),
                _ => End::Branch(Some(taken), Some(fall)),
            }
        }
        (_, &[only]) => End::Go(only),
        _ => End::Switch(next.clone()),
    }
}

/// Where each block goes in the tree.
struct Plan<'a> {
    loops: &'a [Loop],
    ends: Vec<End>,
    /// The blocks that the tree has to hold, in reverse postorder.
    all: Vec<usize>,
    /// The immediate dominator, with the other entries of loops taken away.
    above: Vec<usize>,
    /// The block stands where the one branch to it is.
    inline: Vec<bool>,
    /// For each block, those it dominates that stand after it.
    after: Vec<Vec<usize>>,
    /// For each loop, the blocks that stand after it.
    beyond: Vec<Vec<usize>>,
    /// For each block, the loop it is the header of.
    headed: Vec<usize>,
}

impl<'a> Plan<'a> {
    fn new(loops: &'a [Loop], ends: Vec<End>) -> Self {
        let count = ends.len();
        let ways: Vec<Vec<usize>> = ends.iter().map(End::ways).collect();
        let all = reverse_postorder(&ways);
        let mut innermost = vec![NONE; count];
        let mut headed = vec![NONE; count];
        // Outer loops come first, so the innermost one is written last.
        for (index, found) in loops.iter().enumerate() {
            set(&mut headed, found.header, index);
            for &block in &found.blocks {
                set(&mut innermost, block, index);
            }
        }
        // Without the edges into a loop past its header, the header dominates the loop.
        let kept: Vec<Vec<usize>> = ways
            .iter()
            .enumerate()
            .map(|(from, to)| {
                let enters = |&to: &usize| {
                    apart(loops, at(&innermost, to), from).all(|l| loops.get(l).is_some_and(|f| f.header == to))
                };
                to.iter().copied().filter(enters).collect()
            })
            .collect();
        let order = reverse_postorder(&kept);
        let above = dominators(&kept, &order);

        let mut branches = vec![0_usize; count];
        for &block in &all {
            for &to in ways.get(block).into_iter().flatten() {
                if let Some(n) = branches.get_mut(to) {
                    *n = n.saturating_add(1);
                }
            }
        }
        let single = |block: usize| branches.get(block) == Some(&1);
        let leaf = |block: usize| single(block) && ways.get(block).is_some_and(Vec::is_empty);

        let mut inline = vec![false; count];
        let mut after = vec![Vec::new(); count];
        let mut beyond: Vec<Vec<usize>> = vec![Vec::new(); loops.len()];
        for &block in order.iter().skip(1) {
            let over = at(&above, block);
            if let Some(left) = apart(loops, at(&innermost, over), block).last() {
                if let Some(list) = beyond.get_mut(left) {
                    list.push(block);
                }
            } else if single(block) {
                if let Some(slot) = inline.get_mut(block) {
                    *slot = true;
                }
            } else if let Some(list) = after.get_mut(over) {
                list.push(block);
            }
        }
        // An exit that only returns stands in the loop, where it is branched to, unless it is what `Leave` needs:
        // the one that the header or the end of a turn goes to, when there is no other exit.
        for (found, list) in loops.iter().zip(&mut beyond) {
            let usual = |&block: &usize| {
                let over = at(&above, block);
                over == found.header || ways.get(over).is_some_and(|to| to.contains(&found.header))
            };
            let stays = if list.iter().all(|&b| leaf(b)) {
                list.iter().copied().find(usual).or_else(|| list.first().copied())
            } else {
                None
            };
            list.retain(|&block| {
                let here = leaf(block) && stays != Some(block);
                if here && let Some(slot) = inline.get_mut(block) {
                    *slot = true;
                }
                !here
            });
        }
        Self { loops, ends, all, above, inline, after, beyond, headed }
    }

    fn stands_at(&self, from: usize, to: usize) -> bool {
        self.inline.get(to) == Some(&true) && at(&self.above, to) == from
    }

    /// Whether the way to `to` surely does not fall through to `follow`. Looks only a few blocks ahead.
    fn leaves(&self, mut from: usize, mut to: Option<usize>, follow: Option<usize>) -> bool {
        for _ in 0..8 {
            let Some(block) = to else {
                return true;
            };
            if !self.stands_at(from, block) {
                return follow != Some(block);
            }
            match self.ends.get(block) {
                Some(End::Stop(_)) => return true,
                Some(&End::Go(next)) if self.after.get(block).is_some_and(Vec::is_empty) => {
                    from = block;
                    to = Some(next);
                }
                _ => return false,
            }
        }
        false
    }

    /// Where the way to `to` says `goto`, when it gets there without parting.
    fn goto_of(&self, mut from: usize, mut to: Option<usize>, follow: Option<usize>, around: Around) -> Option<usize> {
        for _ in 0..8 {
            let block = to?;
            if !self.stands_at(from, block) {
                let said = [follow, around.header, around.exit];
                return Some(block).filter(|&block| !said.contains(&Some(block)));
            }
            match self.ends.get(block) {
                Some(&End::Go(next)) if self.after.get(block).is_some_and(Vec::is_empty) => {
                    from = block;
                    to = Some(next);
                }
                _ => return None,
            }
        }
        None
    }
}

/// The loop that a list is inside of.
#[derive(Clone, Copy, Default)]
struct Around {
    header: Option<usize>,
    /// What follows the loop.
    exit: Option<usize>,
}

/// One step of building. `follow` is the block that control reaches by running off the end of what is built.
enum Task {
    /// `body`: the block is the header of a loop whose list is open already.
    Place {
        block: usize,
        follow: Option<usize>,
        around: Around,
        body: bool,
    },
    Way {
        from: usize,
        to: Option<usize>,
        follow: Option<usize>,
        around: Around,
    },
    Open,
    /// Closes the two sides of a branch.
    If(usize),
    /// Closes the one side of a branch that does not come back; the other one follows the `If`.
    Side {
        block: usize,
        taken: bool,
    },
    Switch {
        block: usize,
        arms: usize,
    },
    Loop(usize),
}

struct Tree {
    /// The last is done first.
    tasks: Vec<Task>,
    /// The lists being built, the innermost last.
    lists: Vec<Vec<Node>>,
    placed: Vec<bool>,
}

impl Tree {
    fn push(&mut self, node: Node) {
        if let Some(list) = self.lists.last_mut() {
            list.push(node);
        }
    }

    fn close(&mut self) -> Vec<Node> {
        self.lists.pop().unwrap_or_default()
    }

    fn free(&self, block: usize) -> bool {
        self.placed.get(block) == Some(&false)
    }

    /// Adds tasks in the order they are to be done.
    fn then(&mut self, tasks: Vec<Task>) {
        self.tasks.extend(tasks.into_iter().rev());
    }

    fn run(&mut self, plan: &Plan<'_>, task: Task) {
        match task {
            Task::Place { block, follow, around, body } => self.place(plan, block, follow, around, body),
            Task::Way { from, to, follow, around } => {
                let node = match to {
                    None => Node::Return,
                    Some(to) if plan.stands_at(from, to) && self.free(to) && self.lists.len() <= DEEPEST => {
                        self.tasks.push(Task::Place { block: to, follow, around, body: false });
                        return;
                    }
                    Some(to) if follow == Some(to) => return,
                    Some(to) if around.header == Some(to) => Node::Again,
                    Some(to) if around.exit == Some(to) => Node::Leave,
                    Some(to) => Node::Goto(to),
                };
                self.push(node);
            }
            Task::Open => self.lists.push(Vec::new()),
            Task::If(block) => {
                let other = self.close();
                let taken = self.close();
                self.join(plan, block, taken, other);
            }
            Task::Side { block, taken } => {
                let side = self.close();
                let (taken, other) = if taken { (side, Vec::new()) } else { (Vec::new(), side) };
                self.push(Node::If { block, taken, other });
            }
            Task::Switch { block, arms } => {
                let from = self.lists.len().saturating_sub(arms).max(1);
                let arms = self.lists.split_off(from.min(self.lists.len()));
                self.push(Node::Switch { block, arms });
            }
            Task::Loop(index) => {
                let body = self.close();
                self.push(Node::Loop { index, body });
            }
        }
    }

    /// An `If` with a side that does not come back has the other side after it.
    fn join(&mut self, plan: &Plan<'_>, block: usize, mut taken: Vec<Node>, mut other: Vec<Node>) {
        // Both sides end in the same `goto`: it is said once, after the `If`.
        if let (Some(&Node::Goto(first)), Some(&Node::Goto(second))) = (taken.last(), other.last())
            && first == second
        {
            taken.pop();
            other.pop();
            self.push(Node::If { block, taken, other });
            self.push(Node::Goto(first));
            return;
        }
        let jumps = |side: &[Node]| match side.last() {
            Some(Node::Leave | Node::Again | Node::Goto(_) | Node::Return) => true,
            Some(&Node::Block(last)) => matches!(plan.ends.get(last), Some(End::Stop(false))),
            _ => false,
        };
        let mut rest = Vec::new();
        match (jumps(&taken), jumps(&other)) {
            (true, true) if taken.len() > other.len() => std::mem::swap(&mut rest, &mut taken),
            (true, _) => std::mem::swap(&mut rest, &mut other),
            (false, true) => std::mem::swap(&mut rest, &mut taken),
            (false, false) => {}
        }
        self.push(Node::If { block, taken, other });
        if let Some(list) = self.lists.last_mut() {
            list.append(&mut rest);
        }
    }

    fn place(&mut self, plan: &Plan<'_>, block: usize, follow: Option<usize>, around: Around, body: bool) {
        if !self.free(block) {
            return;
        }
        let index = at(&plan.headed, block);
        // What the walk from a block that no branch leads to has placed already is not placed again.
        let beyond = if body { None } else { plan.beyond.get(index) };
        let beyond: Vec<usize> = beyond.into_iter().flatten().copied().filter(|&b| self.free(b)).collect();
        if !body && index < plan.loops.len() && self.lists.len() <= DEEPEST {
            let exit = beyond.first().copied().or(follow);
            let inside = Around { header: Some(block), exit };
            let mut tasks = vec![
                Task::Open,
                Task::Place { block, follow: Some(block), around: inside, body: true },
                Task::Loop(index),
            ];
            tasks.extend(in_a_row(&beyond, follow, around));
            self.then(tasks);
            return;
        }
        if let Some(placed) = self.placed.get_mut(block) {
            *placed = true;
        }
        self.push(Node::Block(block));
        // `beyond` is not empty here only for a loop too deep to be one.
        let after = plan.after.get(block).into_iter().flatten().copied().filter(|&b| self.free(b));
        let followers: Vec<usize> = after.chain(beyond).collect();
        let next = followers.first().copied().or(follow);
        let way = |to| Task::Way { from: block, to, follow: next, around };
        let mut tasks = Vec::new();
        match plan.ends.get(block) {
            Some(End::Stop(true)) => self.push(Node::Return),
            Some(&End::Go(to)) => tasks.push(way(Some(to))),
            Some(&End::Check(to)) => {
                self.push(Node::Check { block });
                tasks.push(way(Some(to)));
            }
            Some(&End::Branch(taken, other)) => {
                // Two ways to the same `goto` both stay inside the `If`, so that `join` can say it once.
                let goto = plan.goto_of(block, taken, next, around);
                let shared = goto.is_some() && goto == plan.goto_of(block, other, next, around);
                if !shared && plan.leaves(block, taken, next) {
                    tasks.extend([Task::Open, way(taken), Task::Side { block, taken: true }, way(other)]);
                } else if !shared && plan.leaves(block, other, next) {
                    tasks.extend([Task::Open, way(other), Task::Side { block, taken: false }, way(taken)]);
                } else {
                    tasks.extend([Task::Open, way(taken), Task::Open, way(other), Task::If(block)]);
                }
            }
            Some(End::Switch(targets)) => {
                for &to in targets {
                    tasks.extend([Task::Open, way(Some(to))]);
                }
                tasks.push(Task::Switch { block, arms: targets.len() });
            }
            Some(End::Stop(false)) | None => {}
        }
        tasks.extend(in_a_row(&followers, follow, around));
        self.then(tasks);
    }
}

/// Places blocks one after the other, the last one running on to `follow`.
fn in_a_row(blocks: &[usize], follow: Option<usize>, around: Around) -> impl Iterator<Item = Task> + '_ {
    blocks.iter().enumerate().map(move |(i, &block)| {
        let follow = blocks.get(i.saturating_add(1)).copied().or(follow);
        Task::Place { block, follow, around, body: false }
    })
}

fn at(list: &[usize], index: usize) -> usize {
    list.get(index).copied().unwrap_or(NONE)
}

fn set(list: &mut [usize], index: usize, value: usize) {
    if let Some(slot) = list.get_mut(index) {
        *slot = value;
    }
}

/// The blocks that can be reached from block 0.
fn reverse_postorder(ways: &[Vec<usize>]) -> Vec<usize> {
    let mut seen = vec![false; ways.len()];
    let mut order = Vec::new();
    // A block and how many of its ways are done.
    let mut stack = Vec::new();
    if let Some(first) = seen.first_mut() {
        *first = true;
        stack.push((0, 0));
    }
    while let Some((block, done)) = stack.pop() {
        if let Some(&to) = ways.get(block).and_then(|w| w.get(done)) {
            stack.push((block, done + 1));
            if let Some(seen) = seen.get_mut(to)
                && !*seen
            {
                *seen = true;
                stack.push((to, 0));
            }
        } else {
            order.push(block);
        }
    }
    order.reverse();
    order
}

/// The immediate dominator of each block of `order` but the first; `NONE` for the others.
/// Cooper, Harvey and Kennedy, "A Simple, Fast Dominance Algorithm".
fn dominators(ways: &[Vec<usize>], order: &[usize]) -> Vec<usize> {
    let mut number = vec![NONE; ways.len()];
    for (place, &block) in order.iter().enumerate() {
        set(&mut number, block, place);
    }
    // All by place in the order.
    let mut before = vec![Vec::new(); order.len()];
    // Latest first: along a chain of branches to one block, each step of the intersection is then short.
    for (from, &block) in order.iter().enumerate().rev() {
        for &to in ways.get(block).into_iter().flatten() {
            if let Some(list) = before.get_mut(at(&number, to)) {
                list.push(from);
            }
        }
    }
    let mut parent = vec![NONE; order.len()];
    set(&mut parent, 0, 0);
    // The places already walked over for the current block: a path that meets one adds nothing.
    let mut walked = vec![0; order.len()];
    let mut round = 0_usize;
    let mut changed = true;
    while changed {
        changed = false;
        for (place, before) in before.iter().enumerate().skip(1) {
            round = round.wrapping_add(1);
            let mut common = NONE;
            for &from in before {
                if at(&parent, from) == NONE {
                    continue;
                }
                if common == NONE {
                    common = from;
                    continue;
                }
                let mut other = from;
                while other != common && at(&walked, other) != round {
                    if other > common {
                        set(&mut walked, other, round);
                        other = at(&parent, other);
                    } else {
                        set(&mut walked, common, round);
                        common = at(&parent, common);
                    }
                }
            }
            if common != NONE && at(&parent, place) != common {
                set(&mut parent, place, common);
                changed = true;
            }
        }
    }
    let mut above = vec![NONE; ways.len()];
    for (place, &block) in order.iter().enumerate().skip(1) {
        set(&mut above, block, at(order, at(&parent, place)));
    }
    above
}

#[cfg(test)]
mod tests {
    use super::Node::{Again, Block, Check, Goto, Leave, Return};
    use super::*;
    use crate::model::{Class, Facts, Insn, RegSet, VecSet};

    /// One instruction and one block for each flow, at the address of its index.
    fn graph(flows: Vec<Flow>) -> Cfg {
        let facts = Facts {
            class: Class::Other,
            packed: 0,
            mem: None,
            reads: RegSet::default(),
            writes: RegSet::default(),
            vectors_read: VecSet::default(),
            vectors_written: VecSet::default(),
            step: None,
            frame_address: None,
            sp_change: 0,
            kind: 0,
        };
        let insns = (0..).zip(flows).map(|(address, flow)| Insn { address, len: 1, flow, facts: facts.clone() });
        crate::cfg::build(0, insns.collect())
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
    enum To {
        Block(usize),
        Return,
        Nowhere,
    }

    /// Where control goes that runs into the start of `list`.
    fn entry(list: &[Node], follow: To, around: (To, To)) -> To {
        match list.first() {
            None => follow,
            Some(&(Block(b) | Goto(b))) => To::Block(b),
            Some(Node::Loop { body, .. }) => entry(body, To::Nowhere, around),
            Some(Leave) => around.1,
            Some(Again) => around.0,
            Some(Return) => To::Return,
            Some(Node::If { .. } | Check { .. } | Node::Switch { .. }) => To::Nowhere,
        }
    }

    /// For each `Block` node, where the tree says control goes from it.
    fn said(cfg: &Cfg, list: &[Node], follow: To, around: (To, To), out: &mut Vec<(usize, Vec<To>)>) {
        for (i, node) in list.iter().enumerate() {
            let rest = &list[i + 1..];
            let after = entry(rest, follow, around);
            match node {
                &Block(b) => {
                    let mut to = match rest.first() {
                        _ if cfg.blocks[b].next.is_empty() && cfg.blocks[b].never_returns => Vec::new(),
                        Some(Node::If { block, taken, other }) => {
                            assert_eq!(*block, b);
                            let beyond = entry(&rest[1..], follow, around);
                            vec![entry(taken, beyond, around), entry(other, beyond, around)]
                        }
                        Some(Node::Switch { block, arms }) => {
                            assert_eq!(*block, b);
                            let beyond = entry(&rest[1..], follow, around);
                            arms.iter().map(|arm| entry(arm, beyond, around)).collect()
                        }
                        Some(Check { block }) => {
                            assert_eq!(*block, b);
                            vec![entry(&rest[1..], follow, around)]
                        }
                        _ => vec![after],
                    };
                    to.sort_unstable();
                    out.push((b, to));
                }
                Node::Loop { body, .. } => {
                    let header = entry(body, To::Nowhere, around);
                    said(cfg, body, header, (header, after), out);
                }
                Node::If { taken, other, .. } => {
                    said(cfg, taken, after, around, out);
                    said(cfg, other, after, around, out);
                }
                Node::Switch { arms, .. } => {
                    for arm in arms {
                        said(cfg, arm, after, around, out);
                    }
                }
                _ => {}
            }
        }
    }

    /// The contract: each block of the graph once, each of its edges said once.
    fn checked(cfg: &Cfg) -> Vec<Node> {
        let tree = of(cfg, &crate::loops::find(cfg));
        let mut out = Vec::new();
        said(cfg, &tree, To::Nowhere, (To::Nowhere, To::Nowhere), &mut out);
        out.sort();

        let mut expected = Vec::new();
        let mut seen = vec![false; cfg.blocks.len()];
        let mut work = vec![0];
        while let Some(b) = work.pop() {
            if b >= cfg.blocks.len() || std::mem::replace(&mut seen[b], true) {
                continue;
            }
            let block = &cfg.blocks[b];
            let flow = &cfg.insns_of(b).last().unwrap().flow;
            let mut next = block.next.clone();
            if matches!(flow, Flow::Branch(_)) && next.len() == 2 {
                let never = |n: &usize| cfg.blocks[*n].never_returns;
                if next.iter().filter(|n| never(n)).count() == 1 {
                    next.retain(|n| !never(n));
                }
            }
            work.extend(&next);
            let mut to: Vec<To> = next.into_iter().map(To::Block).collect();
            // A branch also leaves when its target or the next instruction is outside the function.
            let count = cfg.blocks.len();
            let leaves = matches!(flow, Flow::Branch(t) if *t >= count as u64 || b + 1 >= count);
            if leaves || matches!(flow, Flow::Return | Flow::TailBranch(_) | Flow::TailCall(_)) {
                to.push(To::Return);
            }
            to.sort_unstable();
            expected.push((b, to));
        }
        expected.sort();
        assert_eq!(out, expected, "{tree:?}");
        tree
    }

    fn when(block: usize, taken: Vec<Node>, other: Vec<Node>) -> Node {
        Node::If { block, taken, other }
    }

    fn turns(index: usize, body: Vec<Node>) -> Node {
        Node::Loop { index, body }
    }

    #[test]
    fn no_blocks_and_straight_code() {
        assert!(of(&Cfg::default(), &[]).is_empty());
        let cfg = graph(vec![Flow::Jump(1), Flow::Jump(2), Flow::Return]);
        assert_eq!(checked(&cfg), [Block(0), Block(1), Block(2), Return]);
    }

    #[test]
    fn if_and_if_else() {
        let cfg = graph(vec![Flow::Branch(2), Flow::Jump(2), Flow::Return]);
        assert_eq!(checked(&cfg), [Block(0), when(0, vec![], vec![Block(1)]), Block(2), Return]);
        let cfg = graph(vec![Flow::Branch(2), Flow::Jump(3), Flow::Jump(3), Flow::Return]);
        assert_eq!(checked(&cfg), [Block(0), when(0, vec![Block(2)], vec![Block(1)]), Block(3), Return]);
    }

    #[test]
    fn the_rest_is_not_nested_in_an_else() {
        let cfg = graph(vec![Flow::Branch(2), Flow::Return, Flow::Jump(3), Flow::Return]);
        assert_eq!(checked(&cfg), [Block(0), when(0, vec![Block(2), Block(3), Return], vec![]), Block(1), Return]);
    }

    #[test]
    fn a_loop_with_a_check_and_one_exit() {
        let cfg = graph(vec![Flow::Jump(1), Flow::Branch(4), Flow::Branch(1), Flow::Return, Flow::Stop]);
        let body = vec![Block(1), Check { block: 1 }, Block(2), when(2, vec![], vec![Leave])];
        assert_eq!(checked(&cfg), [Block(0), turns(0, body), Block(3), Return]);
    }

    #[test]
    fn an_early_return_stands_in_the_loop() {
        let flows = vec![Flow::Jump(1), Flow::Branch(4), Flow::Branch(5), Flow::Jump(1), Flow::Return, Flow::Return];
        let body =
            vec![Block(1), when(1, vec![Leave], vec![]), Block(2), when(2, vec![Block(5), Return], vec![]), Block(3)];
        assert_eq!(checked(&graph(flows)), [Block(0), turns(0, body), Block(4), Return]);
    }

    #[test]
    fn nested_loops() {
        let cfg = graph(vec![Flow::Jump(1), Flow::Jump(2), Flow::Branch(2), Flow::Branch(1), Flow::Return]);
        let inner = turns(1, vec![Block(2), when(2, vec![], vec![Leave])]);
        let outer = turns(0, vec![Block(1), inner, Block(3), when(3, vec![], vec![Leave])]);
        assert_eq!(checked(&cfg), [Block(0), outer, Block(4), Return]);
    }

    #[test]
    fn a_cycle_with_two_entries() {
        let cfg = graph(vec![Flow::Branch(2), Flow::Jump(2), Flow::Branch(1), Flow::Return]);
        let body = vec![Block(1), Block(2), when(2, vec![], vec![Leave])];
        let expected = [Block(0), when(0, vec![Goto(2)], vec![]), turns(0, body), Block(3), Return];
        assert_eq!(checked(&cfg), expected);
    }

    #[test]
    fn two_ways_to_the_same_goto_say_it_once() {
        // 2 parts into 3 and 4, which both go on to 8; 7, reached from both sides of 0, stands before 8.
        let cfg = graph(vec![
            Flow::Branch(5),
            Flow::Branch(7),
            Flow::Branch(4),
            Flow::Jump(8),
            Flow::Jump(8),
            Flow::Branch(7),
            Flow::Jump(8),
            Flow::Jump(8),
            Flow::Return,
        ]);
        let parted = vec![Block(2), when(2, vec![Block(4)], vec![Block(3)]), Goto(8)];
        let first = vec![Block(5), when(5, vec![], vec![Block(6), Goto(8)])];
        let second = vec![Block(1), when(1, vec![], parted)];
        assert_eq!(checked(&cfg), [Block(0), when(0, first, second), Block(7), Block(8), Return]);
    }

    #[test]
    fn a_switch() {
        let cfg = graph(vec![Flow::Switch(vec![1, 2, 1]), Flow::Jump(3), Flow::Jump(3), Flow::Return]);
        let arms = vec![vec![Block(1)], vec![Block(2)]];
        assert_eq!(checked(&cfg), [Block(0), Node::Switch { block: 0, arms }, Block(3), Return]);
    }

    #[test]
    fn unreachable_code_panics_and_a_tail_branch() {
        let cfg = graph(vec![Flow::Jump(2), Flow::Return, Flow::Return]);
        assert_eq!(checked(&cfg), [Block(0), Block(2), Return]);
        assert_eq!(checked(&graph(vec![Flow::Jump(1), Flow::Stop])), [Block(0), Block(1)]);
        let cfg = graph(vec![Flow::TailBranch(100), Flow::Return]);
        assert_eq!(checked(&cfg), [Block(0), when(0, vec![Return], vec![]), Block(1), Return]);
        checked(&graph(vec![Flow::Branch(100), Flow::Return]));
        checked(&graph(vec![Flow::Branch(1), Flow::Return]));
    }

    #[test]
    fn loops_that_do_not_fit_the_graph_are_borne() {
        let cfg = graph(vec![Flow::Jump(1), Flow::Return]);
        let odd = Loop { header: 9, blocks: vec![1, 9], parent: Some(7), other_entries: vec![] };
        assert_eq!(of(&cfg, &[odd]).first(), Some(&Block(0)));
    }

    #[test]
    fn any_graph_keeps_the_contract() {
        let mut state = 1_u64;
        let mut random = |below: u64| {
            state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            (state >> 33) % below
        };
        for _ in 0..20_000 {
            let count = 1 + random(10);
            let flows = (0..count)
                .map(|_| match random(8) {
                    0 => Flow::Return,
                    1 => Flow::Stop,
                    2 => Flow::Jump(random(count)),
                    3 => Flow::Switch(vec![random(count), random(count), random(count)]),
                    _ => Flow::Branch(random(count)),
                })
                .collect();
            checked(&graph(flows));
        }
    }

    fn depth(list: &[Node]) -> usize {
        let inner = list.iter().map(|node| match node {
            Node::Loop { body, .. } => depth(body),
            Node::If { taken, other, .. } => depth(taken).max(depth(other)),
            Node::Switch { arms, .. } => arms.iter().map(|a| depth(a)).max().unwrap_or(0),
            _ => 0,
        });
        1 + inner.max().unwrap_or(0)
    }

    #[test]
    fn many_early_returns_stay_flat() {
        let count = 3_000;
        let mut flows: Vec<Flow> = (0..count).map(|i| Flow::Branch(count + 1 + i)).collect();
        flows.extend((0..=count).map(|_| Flow::Return));
        assert_eq!(depth(&checked(&graph(flows))), 2);
    }

    #[test]
    fn deep_nesting_is_cut_off() {
        // Each branch skips to a join of its own, the joins in the opposite order: ifs inside ifs.
        let count = 1_000;
        let mut flows: Vec<Flow> = (0..count).map(|i| Flow::Branch(2 * count - i)).collect();
        flows.extend((count..2 * count).map(|i| Flow::Jump(i + 1)));
        flows.push(Flow::Return);
        assert!(depth(&checked(&graph(flows))) <= DEEPEST + 2);
    }
}
