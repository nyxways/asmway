//! Who calls whom, over any number of steps.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use super::{Index, UseKind};

/// How many steps to go each way. `None`: not that way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub up: Option<u32>,
    pub down: Option<u32>,
    /// The most rows of one way.
    pub rows: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tree {
    pub root: usize,
    pub up: Option<Branch>,
    pub down: Option<Branch>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Branch {
    /// A caller or callee, and after it those of its own.
    pub rows: Vec<Row>,
    /// There were more rows than wanted.
    pub cut: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    /// 1 for those of the root.
    pub depth: u32,
    /// The one that the row belongs to.
    pub parent: usize,
    /// `None`: calls whose target is not known.
    pub symbol: Option<usize>,
    pub calls: u32,
    /// Places where it was inlined. Only on the way up: a function can hold hundreds of them.
    pub inlined: u32,
    /// What follows from it is in an earlier row.
    pub again: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Path {
    /// Calls, into `Index::uses`. Empty: there is no way.
    pub steps: Vec<usize>,
    /// How many calls to a target that is not known are in what can be reached. Only counted when there is no way.
    pub unknown: u32,
}

/// One neighbour: the symbol, its calls and its inlined copies.
type Edge = (usize, u32, u32);

impl Index<'_> {
    /// One for each of the symbols.
    #[must_use]
    pub fn trees(&self, symbols: &[usize], limits: Limits) -> Vec<Tree> {
        let mut down = vec![Vec::new(); self.symbols.len()];
        let mut up = vec![Vec::new(); self.symbols.len()];
        let mut counts: BTreeMap<(usize, usize), (usize, u32, u32)> = BTreeMap::new();
        for (order, one) in self.uses.iter().enumerate() {
            let (Some(from), Some(to)) = (one.from, one.to) else { continue };
            let (calls, inlined) = match one.kind {
                UseKind::Call => (1, 0),
                UseKind::Inlined => (0, 1),
                _ => continue,
            };
            let count = counts.entry((from, to)).or_insert((order, 0, 0));
            count.1 += calls;
            count.2 += inlined;
        }
        let mut edges: Vec<_> = counts.into_iter().collect();
        // In the order of the code.
        edges.sort_by_key(|&(_, (order, ..))| order);
        for ((from, to), (_, calls, inlined)) in edges {
            if calls > 0
                && let Some(list) = down.get_mut(from)
            {
                list.push((to, calls, 0));
            }
            if let Some(list) = up.get_mut(to) {
                list.push((from, calls, inlined));
            }
        }
        let tree = |&root: &usize| Tree {
            root,
            up: limits.up.map(|depth| walk(root, &up, &[], depth, limits.rows)),
            down: limits.down.map(|depth| walk(root, &down, &self.unknown, depth, limits.rows)),
        };
        symbols.iter().map(tree).collect()
    }

    /// A shortest way of calls from one of `from` to one of `to`.
    #[must_use]
    pub fn path(&self, from: &[usize], to: &[usize]) -> Path {
        let mut calls: Vec<Vec<usize>> = vec![Vec::new(); self.symbols.len()];
        for (at, one) in self.uses.iter().enumerate() {
            if one.kind == UseKind::Call
                && let Some(list) = one.from.and_then(|from| calls.get_mut(from))
            {
                list.push(at);
            }
        }
        // The call that first led to each symbol.
        let mut reached: BTreeMap<usize, usize> = BTreeMap::new();
        let mut open: VecDeque<usize> = from.iter().copied().collect();
        let mut seen: BTreeSet<usize> = from.iter().copied().collect();
        let mut unknown = 0;
        while let Some(symbol) = open.pop_front() {
            unknown += self.unknown.get(symbol).copied().unwrap_or(0);
            for &call in calls.get(symbol).into_iter().flatten() {
                let Some(target) = self.uses.get(call).and_then(|one| one.to) else { continue };
                if to.contains(&target) {
                    let mut steps = vec![call];
                    let mut at = symbol;
                    while let Some(&before) = reached.get(&at) {
                        steps.push(before);
                        let Some(caller) = self.uses.get(before).and_then(|one| one.from) else { break };
                        at = caller;
                    }
                    steps.reverse();
                    return Path { steps, unknown: 0 };
                }
                if seen.insert(target) {
                    reached.insert(target, call);
                    open.push_back(target);
                }
            }
        }
        Path { steps: Vec::new(), unknown }
    }
}

/// The rows below `root`, each followed by its own.
fn walk(root: usize, edges: &[Vec<Edge>], unknown: &[u32], depth: u32, limit: usize) -> Branch {
    let mut branch = Branch::default();
    let mut open: BTreeSet<usize> = BTreeSet::new();
    let below = |symbol: usize, depth: u32| {
        let row = |&(to, calls, inlined): &Edge| Row {
            depth,
            parent: symbol,
            symbol: Some(to),
            calls,
            inlined,
            again: false,
        };
        let mut rows: Vec<Row> = edges.get(symbol).into_iter().flatten().map(row).collect();
        let calls = unknown.get(symbol).copied().unwrap_or(0);
        if calls > 0 {
            rows.push(Row { depth, parent: symbol, symbol: None, calls, inlined: 0, again: false });
        }
        rows.reverse();
        rows
    };
    if depth == 0 {
        return branch;
    }
    open.insert(root);
    let mut stack = below(root, 1);
    while let Some(mut row) = stack.pop() {
        if branch.rows.len() == limit {
            branch.cut = true;
            break;
        }
        if let Some(symbol) = row.symbol.filter(|_| row.depth < depth) {
            let rows = below(symbol, row.depth + 1);
            if open.insert(symbol) {
                stack.extend(rows);
            } else {
                row.again = !rows.is_empty();
            }
        }
        branch.rows.push(row);
    }
    branch
}
