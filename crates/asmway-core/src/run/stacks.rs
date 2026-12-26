//! Who called a function, who called those, and so on: up to where its time comes from.

use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;

use serde::{Deserialize, Serialize};

use crate::index::is_like;
use crate::run::cycles::grouped;
use crate::run::profile::percent;

/// A caller is shown from this share of the time of the function on, in percent.
const LEAST: u64 = 2;
/// The most callers of one function that are shown.
const CALLERS: usize = 8;
/// The most callers of callers. A row is indented by its depth.
const DEPTH: usize = 40;
/// The most functions of one question.
const FUNCTIONS: usize = 5;

/// The names of the functions that called each other, joined where they start the same.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stacks {
    names: Vec<Name>,
    /// A parent stands before its children.
    nodes: Vec<Node>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Name {
    name: String,
    /// The code of a library in every place.
    library: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Node {
    /// Into `nodes`.
    parent: Option<usize>,
    /// Into `names`. `null`: what called the next one is not known.
    name: Option<usize>,
    /// What was measured right here: samples, or microseconds in a file.
    time: u64,
}

/// Puts stacks together, with what is there already.
#[derive(Default)]
pub(super) struct Builder {
    stacks: Stacks,
    names: HashMap<String, usize>,
    nodes: HashMap<(Option<usize>, Option<usize>), usize>,
}

impl Builder {
    pub(super) fn name(&mut self, name: &str, library: bool) -> usize {
        let names = &mut self.stacks.names;
        let at = match self.names.get(name) {
            Some(&at) => at,
            None => {
                names.push(Name { name: name.to_owned(), library: true });
                self.names.insert(name.to_owned(), names.len() - 1);
                names.len() - 1
            }
        };
        if let Some(known) = names.get_mut(at) {
            known.library &= library;
        }
        at
    }

    /// The node for `name` below `parent`, with so much more time.
    pub(super) fn node(&mut self, parent: Option<usize>, name: Option<usize>, time: u64) -> usize {
        let nodes = &mut self.stacks.nodes;
        let at = *self.nodes.entry((parent, name)).or_insert_with(|| {
            nodes.push(Node { parent, name, time: 0 });
            nodes.len() - 1
        });
        self.time(at, time);
        at
    }

    pub(super) fn time(&mut self, node: usize, time: u64) {
        if let Some(node) = self.stacks.nodes.get_mut(node) {
            node.time = node.time.saturating_add(time);
        }
    }

    /// Adds those of another run, in its own measure of time.
    pub(super) fn add(&mut self, other: &Stacks, of: impl Fn(u64) -> u64) {
        let names: Vec<usize> = other.names.iter().map(|name| self.name(&name.name, name.library)).collect();
        let mut placed: Vec<usize> = Vec::with_capacity(other.nodes.len());
        for node in &other.nodes {
            let parent = node.parent.and_then(|parent| placed.get(parent)).copied();
            let name = node.name.and_then(|name| names.get(name)).copied();
            placed.push(self.node(parent, name, of(node.time)));
        }
    }

    pub(super) fn finish(self) -> Stacks {
        self.stacks
    }
}

/// A caller, and the function of a library that it called through.
type Step = (Option<usize>, Option<usize>);

/// Callers with the time that they brought, each with its own callers.
#[derive(Default)]
struct Tree {
    time: u64,
    callers: BTreeMap<Step, Tree>,
}

impl Stacks {
    /// Whether a file that says so could be made by `finish`.
    pub(super) fn is_whole(&self) -> bool {
        self.nodes.iter().enumerate().all(|(at, node)| {
            node.parent.is_none_or(|parent| parent < at) && node.name.is_none_or(|name| name < self.names.len())
        })
    }

    /// The names of all functions and modules in it.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.names.iter().map(|name| name.name.as_str())
    }

    /// The callers of the functions and modules that `text` names, those with the most time first. `micros` is the
    /// time of the whole run. `None`: nothing has the name.
    #[must_use]
    pub fn callers(&self, text: &str, micros: u64) -> Option<String> {
        let all = self.nodes.iter().fold(0_u64, |sum, node| sum.saturating_add(node.time));
        let mut found: Vec<(usize, Tree)> = self.named(text).into_iter().map(|name| (name, self.tree(name))).collect();
        if found.is_empty() {
            return None;
        }
        found.sort_by_key(|(name, tree)| (Reverse(tree.time), *name));
        let mut out = String::new();
        for (name, tree) in found.iter().take(FUNCTIONS) {
            let time = u128::from(tree.time) * u128::from(micros) / u128::from(all.max(1));
            let share = percent(tree.time.into(), all.into());
            let name = self.name(Some(*name));
            let _ = writeln!(out, "{}  {} ms  {name}", share.trim_start(), grouped((time + 500) / 1000));
            if tree.callers.is_empty() {
                out.push_str("  no known caller\n");
            }
            self.write(&mut out, tree, tree.time, 1);
        }
        if let Some(more) = found.len().checked_sub(FUNCTIONS).filter(|&more| more > 0) {
            let s = if more == 1 { "" } else { "s" };
            let _ = writeln!(out, "{more} more name{s} with {text}");
        }
        Some(out)
    }

    fn name(&self, name: Option<usize>) -> &str {
        name.and_then(|name| self.names.get(name)).map_or("an unknown function", |name| &name.name)
    }

    /// The one with this whole name, or else those that end in it, or else those that have it in them.
    fn named(&self, text: &str) -> Vec<usize> {
        let end = format!("::{text}");
        let stages: [&dyn Fn(&str) -> bool; 3] = [&|name| name == text, &|name| name.ends_with(&end), &|name| {
            if text.contains('*') { is_like(name, text) } else { name.contains(text) }
        }];
        let found = |fits: &dyn Fn(&str) -> bool| -> Vec<usize> {
            (0..).zip(&self.names).filter(|(_, name)| fits(&name.name)).map(|(at, _)| at).collect()
        };
        stages.into_iter().map(found).find(|found| !found.is_empty()).unwrap_or_default()
    }

    /// In several calls of a recursive function, a sample counts for the outermost one.
    fn tree(&self, name: usize) -> Tree {
        let mut tree = Tree::default();
        let mut above = Vec::new();
        for node in self.nodes.iter().filter(|node| node.time > 0) {
            above.clear();
            above.extend(std::iter::successors(Some(node), |node| self.nodes.get(node.parent?)).map(|node| node.name));
            let Some(at) = above.iter().rposition(|&other| other == Some(name)) else { continue };
            tree.time = tree.time.saturating_add(node.time);
            let mut place = &mut tree;
            for step in self.steps(name, above.get(at + 1..).unwrap_or_default()) {
                place = place.callers.entry(step).or_default();
                place.time = place.time.saturating_add(node.time);
            }
        }
        tree
    }

    /// The functions of the user among the callers, the nearest first and each once, with what is between them. Without
    /// any, the nearest one of a library.
    fn steps(&self, name: usize, mut above: &[Option<usize>]) -> Vec<Step> {
        let is_users = |at: &Option<usize>| at.and_then(|at| self.names.get(at)).is_some_and(|name| !name.library);
        let mut steps: Vec<Step> = Vec::new();
        while let Some(&nearest) = above.first() {
            let Some(at) = above.iter().position(is_users) else {
                if above.last() == Some(&None) {
                    steps.push((None, nearest));
                } else if steps.is_empty() {
                    steps.push((nearest, None));
                }
                break;
            };
            let user = above.get(at).copied().flatten();
            // A recursive one would be its own caller without end.
            if user != Some(name) && steps.iter().all(|(known, _)| *known != user) {
                // Further up, what is between says little of the function that is looked at.
                steps.push((user, nearest.filter(|_| nearest != user && steps.is_empty())));
            }
            above = above.get(at + 1..).unwrap_or_default();
        }
        steps
    }

    /// A caller without a share brought all that the one above it did.
    fn write(&self, out: &mut String, tree: &Tree, all: u64, depth: usize) {
        if depth > DEPTH {
            return;
        }
        let share = |time: u64| (u128::from(time) * 200 + u128::from(all)) / (u128::from(all) * 2).max(1);
        let indent = depth * 2;
        let callers = sorted(tree);
        let shown = callers.iter().take(CALLERS);
        let shown =
            shown.take_while(|(_, caller)| caller.time.saturating_mul(100) >= all.saturating_mul(LEAST)).count();
        for (step, caller) in callers.iter().take(shown) {
            let _ = writeln!(out, "{:indent$}{:>3} %  {}", "", share(caller.time), self.step(step));
            let mut last = *caller;
            while let Some((step, next)) = sorted(last).first().filter(|(_, next)| share(next.time) == share(last.time))
            {
                let _ = writeln!(out, "{:indent$}       {}", "", self.step(step));
                last = next;
            }
            self.write(out, last, all, depth + 1);
        }
        let left = callers.iter().skip(shown).fold(0_u64, |sum, (_, caller)| sum.saturating_add(caller.time));
        if share(left) > 0 {
            let _ = writeln!(out, "{:indent$}{:>3} %  others", "", share(left));
        }
    }

    fn step(&self, (name, through): &Step) -> String {
        let through = through.map(|name| format!(", through {}", self.name(Some(name)))).unwrap_or_default();
        format!("{}{through}", self.name(*name))
    }
}

/// The callers with the most time first.
fn sorted(tree: &Tree) -> Vec<(&Step, &Tree)> {
    let mut callers: Vec<(&Step, &Tree)> = tree.callers.iter().collect();
    callers.sort_by_key(|(step, caller)| (Reverse(caller.time), **step));
    callers
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each stack from the start of the thread on. A name with `std` is of a library, and `?` is not known.
    fn stacks(list: &[(&str, u64)]) -> Stacks {
        let mut builder = Builder::default();
        for (stack, time) in list {
            let mut at = None;
            let names: Vec<&str> = stack.split(' ').collect();
            for (depth, name) in names.iter().enumerate() {
                let name = (*name != "?").then(|| builder.name(name, name.starts_with("std")));
                at = Some(builder.node(at, name, if depth + 1 == names.len() { *time } else { 0 }));
            }
        }
        builder.finish()
    }

    fn callers(list: &[(&str, u64)], text: &str) -> String {
        stacks(list).callers(text, 1_000_000).unwrap()
    }

    #[test]
    fn up_to_where_the_time_comes_from() {
        let list =
            [("std::start main load copy", 30), ("std::start main save write copy", 50), ("std::start main", 20)];
        assert_eq!(
            callers(&list, "copy"),
            "80.0 %  800 ms  copy\n   63 %  write\n         save\n         main\n   38 %  load\n         main\n"
        );
    }

    #[test]
    fn libraries_and_what_is_not_known() {
        assert_eq!(
            callers(&[("main std::sort std::swap copy", 1)], "copy"),
            "100.0 %  1,000 ms  copy\n  100 %  main, through std::swap\n"
        );
        assert_eq!(callers(&[("std::start std::run copy", 1)], "copy"), "100.0 %  1,000 ms  copy\n  100 %  std::run\n");
        assert_eq!(
            callers(&[("? std::run copy", 1), ("? load copy", 1)], "copy"),
            "100.0 %  1,000 ms  copy\n   50 %  an unknown function, through std::run\n   50 %  load\n         an unknown function\n"
        );
        assert_eq!(callers(&[("main", 1)], "main"), "100.0 %  1,000 ms  main\n  no known caller\n");
    }

    #[test]
    fn recursion_ends() {
        // Of the two calls of `walk` the outer one counts, and `a` and `b` call each other.
        assert_eq!(callers(&[("main walk walk", 1)], "walk"), "100.0 %  1,000 ms  walk\n  100 %  main\n");
        assert_eq!(
            callers(&[("main a b a b copy", 1)], "copy"),
            "100.0 %  1,000 ms  copy\n  100 %  b\n         a\n         main\n"
        );
    }

    #[test]
    fn a_way_that_parts() {
        let list = [("a load copy", 2), ("b std::run load copy", 1), ("c load copy", 1)];
        assert_eq!(
            callers(&list, "copy"),
            "100.0 %  1,000 ms  copy\n  100 %  load\n     50 %  a\n     25 %  b\n     25 %  c\n"
        );
    }

    #[test]
    fn small_callers_are_one_line() {
        let text = callers(&[("a copy", 97), ("b copy", 1), ("c copy", 1), ("d copy", 1)], "copy");
        assert_eq!(text, "100.0 %  1,000 ms  copy\n   97 %  a\n    3 %  others\n");
    }

    #[test]
    fn what_a_text_names() {
        let list = [("app::read", 3), ("app::read_all", 5), ("sys::read_all", 1)];
        assert!(callers(&list, "read").starts_with("33.3 %  333 ms  app::read\n"));
        let several = callers(&list, "read_all");
        assert!(several.contains("app::read_all\n") && several.contains("sys::read_all\n"), "{several}");
        assert_eq!(callers(&list, "app::*").lines().count(), 4);
        assert_eq!(stacks(&list).callers("nobody", 1), None);
        let many: Vec<(String, u64)> = (0..7).map(|at| (format!("f{at}"), 1)).collect();
        let many: Vec<(&str, u64)> = many.iter().map(|(name, time)| (name.as_str(), *time)).collect();
        assert!(callers(&many, "f").ends_with("2 more names with f\n"));
    }

    #[test]
    fn a_damaged_file() {
        let mut one = stacks(&[("main copy", 1)]);
        assert!(one.is_whole());
        one.nodes[0].parent = Some(1);
        assert!(!one.is_whole());
        one.nodes[0].parent = None;
        one.nodes[0].name = Some(9);
        assert!(!one.is_whole());
    }
}
