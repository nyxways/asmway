//! One function as a Mermaid flowchart.

use std::collections::{BTreeMap, BTreeSet};

use crate::model::{Body, Check, Flow, Function, Image, Loop};
use crate::{describe, names};

/// Above this many nodes only the loops and the way between them are drawn.
const LIMIT: usize = 60;

/// Deeper subgraphs are not indented further, so that the text does not grow with the square of the nesting.
const INDENT: usize = 8;

/// What one block, or several blocks drawn as one, have to show.
#[derive(Default)]
struct Part {
    /// How often each display name is called. Empty text: a call without a name.
    calls: BTreeMap<String, u32>,
    /// The words for the check and the label of where it goes.
    check: Option<(&'static str, String)>,
    header: bool,
    /// How the function is left at the end of the block.
    end: Option<String>,
    /// A conditional jump to another function.
    tail: Option<String>,
}

impl Part {
    /// Nothing but calls, if any.
    fn straight(&self) -> bool {
        self.check.is_none() && !self.header && self.end.is_none() && self.tail.is_none()
    }

    fn plain(&self) -> bool {
        self.straight() && self.calls.is_empty()
    }

    fn label(&self) -> String {
        let mut words: Vec<String> = self.calls.iter().map(|(name, &count)| called(name, count)).collect();
        words.extend(self.check.iter().map(|(kind, _)| format!("{kind} check")));
        words.extend(self.end.clone());
        if words.is_empty() {
            words.push(if self.header { "loop" } else { "code" }.to_owned());
        }
        words.join(", ")
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Form {
    Start,
    Code,
    Check,
    End,
    Panic,
}

struct Node {
    label: String,
    form: Form,
    /// The innermost loop, in whose subgraph the node stands.
    home: Option<usize>,
    header: bool,
    /// A run of plain code, which is drawn only where paths part or meet.
    plain: bool,
    drawn: bool,
}

impl Node {
    fn new(label: String, form: Form) -> Self {
        Self { label, form, home: None, header: false, plain: false, drawn: true }
    }
}

#[derive(Default)]
struct Graph {
    nodes: Vec<Node>,
    /// The successors of each node.
    next: Vec<BTreeSet<usize>>,
    /// From a check to what it calls.
    dotted: BTreeSet<(usize, usize)>,
    panics: BTreeMap<String, usize>,
}

impl Graph {
    fn add(&mut self, node: Node) -> usize {
        self.nodes.push(node);
        self.next.push(BTreeSet::new());
        self.nodes.len().saturating_sub(1)
    }

    fn edge(&mut self, from: usize, to: usize) {
        if let Some(next) = self.next.get_mut(from) {
            next.insert(to);
        }
    }

    /// One node for each function that does not return, however many checks go there.
    fn panic(&mut self, label: String) -> usize {
        if let Some(&at) = self.panics.get(&label) {
            return at;
        }
        let at = self.add(Node::new(label.clone(), Form::Panic));
        self.panics.insert(label, at);
        at
    }
}

/// Loops and checks, without the plain blocks between them. Starts with `flowchart TD`, without a code fence.
#[must_use]
pub fn chart(image: &Image, function: &Function, body: &Body) -> String {
    let mut graph = graph(image, function, body);
    let fold = hide(&mut graph);
    let edges = edges(&graph, fold);
    text(&graph, &edges, body)
}

/// Every block that returns, as nodes. Node 0 is the entry.
fn graph(image: &Image, function: &Function, body: &Body) -> Graph {
    let cfg = &body.cfg;
    let mut graph = Graph::default();
    let title = function.name.as_deref().map_or_else(|| "entry".to_owned(), names::display);
    let entry = graph.add(Node::new(title, Form::Start));

    let home = innermost(cfg.blocks.len(), &body.loops);
    let mut parts = parts(image, body);

    // Blocks that are drawn as one, by the smallest of them.
    let mut joined: Vec<usize> = (0..cfg.blocks.len()).collect();
    for (at, (block, part)) in cfg.blocks.iter().zip(&parts).enumerate() {
        let Some(part) = part else { continue };
        for &to in &block.next {
            let Some(Some(other)) = parts.get(to) else { continue };
            let chain = block.next.len() == 1 && cfg.blocks.get(to).is_some_and(|b| b.before.len() == 1);
            let alike = (part.plain() && other.plain())
                || (chain && part.straight() && other.straight() && !part.plain() && !other.plain());
            if alike && home.get(at) == home.get(to) {
                let (a, b) = (root(&mut joined, at), root(&mut joined, to));
                if let Some(slot) = joined.get_mut(a.max(b)) {
                    *slot = a.min(b);
                }
            }
        }
    }
    for at in 0..cfg.blocks.len() {
        let into = root(&mut joined, at);
        if into == at {
            continue;
        }
        let calls = parts.get_mut(at).and_then(Option::as_mut).map(|part| std::mem::take(&mut part.calls));
        if let (Some(calls), Some(Some(part))) = (calls, parts.get_mut(into)) {
            for (name, count) in calls {
                let sum = part.calls.entry(name).or_default();
                *sum = sum.saturating_add(count);
            }
        }
    }

    let mut node_of: Vec<Option<usize>> = Vec::with_capacity(cfg.blocks.len());
    for (at, part) in parts.iter().enumerate() {
        let into = root(&mut joined, at);
        let node = if into == at {
            part.as_ref().map(|part| {
                let form = if part.check.is_some() {
                    Form::Check
                } else if part.end.is_some() {
                    Form::End
                } else {
                    Form::Code
                };
                graph.add(Node {
                    home: home.get(at).copied().flatten(),
                    header: part.header,
                    plain: part.plain(),
                    ..Node::new(part.label(), form)
                })
            })
        } else {
            node_of.get(into).copied().flatten()
        };
        node_of.push(node);
    }

    if let Some(&Some(first)) = node_of.first() {
        graph.edge(entry, first);
    } else if let Some(target) = cfg.insns.iter().find_map(|insn| match insn.flow {
        Flow::LastCall(target) => Some(target),
        _ => None,
    }) {
        let name = target.and_then(|at| image.name_at(at));
        let panic = graph.panic(name.map_or_else(|| "panic".to_owned(), names::display));
        graph.edge(entry, panic);
    }

    for (at, (block, part)) in cfg.blocks.iter().zip(parts).enumerate() {
        let (Some(part), Some(&Some(from))) = (part, node_of.get(at)) else { continue };
        for &to in &block.next {
            // An edge between two blocks of one node is inside of it.
            if let Some(&Some(node)) = node_of.get(to)
                && (node != from || to == at)
            {
                graph.edge(from, node);
            }
        }
        if let Some((_, label)) = part.check {
            let panic = graph.panic(label);
            graph.dotted.insert((from, panic));
        }
        if let Some(label) = part.tail {
            let tail = graph.add(Node::new(label, Form::End));
            graph.edge(from, tail);
        }
    }
    graph
}

/// The innermost loop of each block, which is the smallest one that holds it.
fn innermost(blocks: usize, loops: &[Loop]) -> Vec<Option<usize>> {
    let mut home: Vec<Option<usize>> = vec![None; blocks];
    for (index, one) in loops.iter().enumerate() {
        for &block in &one.blocks {
            if let Some(slot) = home.get_mut(block)
                && slot.and_then(|old| loops.get(old)).is_none_or(|old| one.blocks.len() < old.blocks.len())
            {
                *slot = Some(index);
            }
        }
    }
    home
}

/// `None` for a block that never returns.
fn parts(image: &Image, body: &Body) -> Vec<Option<Part>> {
    let checks: BTreeMap<u64, &Check> =
        body.shapes.iter().chain([&body.outside]).flat_map(|s| &s.checks).map(|c| (c.address, c)).collect();
    let headers: BTreeSet<usize> = body.loops.iter().map(|one| one.header).collect();
    let name = |target: Option<u64>| target.and_then(|at| image.name_at(at)).map(names::display);
    let tail = |target| match name(target) {
        Some(name) => format!("tail call {name}"),
        None => "tail call".to_owned(),
    };
    let mut all = Vec::with_capacity(body.cfg.blocks.len());
    for (at, block) in body.cfg.blocks.iter().enumerate() {
        if block.never_returns {
            all.push(None);
            continue;
        }
        let mut part = Part { header: headers.contains(&at), ..Part::default() };
        let insns = body.cfg.insns_of(at);
        for insn in insns {
            if let Flow::Call(target) = insn.flow {
                let count = part.calls.entry(name(target).unwrap_or_default()).or_default();
                *count = count.saturating_add(1);
            }
        }
        if let Some(last) = insns.last() {
            match last.flow {
                Flow::Return => part.end = Some("return".to_owned()),
                Flow::TailCall(target) => part.end = Some(tail(target)),
                Flow::TailBranch(target) => part.tail = Some(tail(Some(target))),
                _ => {}
            }
            part.check = checks.get(&last.address).map(|check| {
                let to = check.name.as_deref().map_or_else(|| "panic".to_owned(), names::display);
                (describe::check(check.kind), to)
            });
        }
        all.push(Some(part));
    }
    all
}

fn called(name: &str, count: u32) -> String {
    match (name.is_empty(), count) {
        (true, 1) => "call".to_owned(),
        (true, _) => format!("{count} calls"),
        (false, 1) => format!("call {name}"),
        (false, _) => format!("{count} calls to {name}"),
    }
}

fn root(joined: &mut [usize], mut at: usize) -> usize {
    while let Some(&up) = joined.get(at) {
        if up == at {
            break;
        }
        let above = joined.get(up).copied().unwrap_or(up);
        if let Some(slot) = joined.get_mut(at) {
            *slot = above;
        }
        at = above;
    }
    at
}

/// Says which nodes are not drawn. In a graph that is too large, returns the one node that stands for every end.
fn hide(graph: &mut Graph) -> Option<usize> {
    let mut before = vec![0_usize; graph.nodes.len()];
    for &to in graph.next.iter().flatten() {
        if let Some(count) = before.get_mut(to) {
            *count = count.saturating_add(1);
        }
    }
    for ((node, next), before) in graph.nodes.iter_mut().zip(&graph.next).zip(before) {
        node.drawn = !node.plain || before > 1 || next.len() != 1;
    }
    if graph.nodes.iter().filter(|node| node.drawn).count() <= LIMIT {
        return None;
    }
    for node in &mut graph.nodes {
        node.drawn = node.form == Form::Start || node.header;
    }
    let returns = graph.nodes.iter().any(|node| node.form == Form::End);
    returns.then(|| graph.add(Node::new("return".to_owned(), Form::End)))
}

/// The edges between drawn nodes, through those that are not drawn.
fn edges(graph: &Graph, fold: Option<usize>) -> BTreeSet<(usize, usize)> {
    let mut edges = BTreeSet::new();
    // The last node whose walk came here.
    let mut seen = vec![usize::MAX; graph.nodes.len()];
    for (from, (node, next)) in graph.nodes.iter().zip(&graph.next).enumerate() {
        if !node.drawn {
            continue;
        }
        let mut open: Vec<usize> = next.iter().copied().collect();
        while let Some(mut to) = open.pop() {
            if let Some(fold) = fold
                && graph.nodes.get(to).is_some_and(|n| n.form == Form::End && !n.header)
            {
                to = fold;
            }
            let Some(mark) = seen.get_mut(to) else { continue };
            if *mark == from {
                continue;
            }
            *mark = from;
            if graph.nodes.get(to).is_some_and(|n| n.drawn) {
                edges.insert((from, to));
            } else {
                open.extend(graph.next.get(to).into_iter().flatten().copied());
            }
        }
    }
    edges
}

enum Task {
    Open(usize, usize),
    Close(usize),
}

fn text(graph: &Graph, edges: &BTreeSet<(usize, usize)>, body: &Body) -> String {
    // Numbers without gaps, so that what is not drawn does not show in the text.
    let mut ids = vec![None; graph.nodes.len()];
    let mut inside: BTreeMap<Option<usize>, Vec<(usize, &Node)>> = BTreeMap::new();
    let drawn = graph.nodes.iter().enumerate().filter(|(_, node)| node.drawn);
    for (id, (at, node)) in drawn.enumerate() {
        if let Some(slot) = ids.get_mut(at) {
            *slot = Some(id);
        }
        let home = node.home.filter(|&home| home < body.loops.len());
        inside.entry(home).or_default().push((id, node));
    }

    let mut lines = vec!["flowchart TD".to_owned()];
    let declare = |lines: &mut Vec<String>, home: Option<usize>, depth: usize| {
        for &(id, node) in inside.get(&home).into_iter().flatten() {
            let (open, close) = match node.form {
                Form::Start | Form::End => ("([", "])"),
                Form::Code => ("[", "]"),
                Form::Check => ("{", "}"),
                Form::Panic => ("[[", "]]"),
            };
            lines.push(format!("{}b{id}{open}\"{}\"{close}", indent(depth), escape(&node.label)));
        }
    };
    declare(&mut lines, None, 0);

    let mut children = vec![Vec::new(); body.loops.len()];
    let mut roots = Vec::new();
    for (index, one) in body.loops.iter().enumerate() {
        // An outer loop comes before its inner ones; anything else is not followed, so that there is no cycle.
        match one.parent.filter(|&parent| parent < index).and_then(|parent| children.get_mut(parent)) {
            Some(list) => list.push(index),
            None => roots.push(index),
        }
    }
    let mut tasks: Vec<Task> = roots.into_iter().rev().map(|index| Task::Open(index, 0)).collect();
    while let Some(task) = tasks.pop() {
        match task {
            Task::Open(index, depth) => {
                let number = index.saturating_add(1);
                let shape = body.shapes.get(index).map(describe::shape).unwrap_or_default();
                let title = if shape.is_empty() { format!("L{number}") } else { format!("L{number}: {shape}") };
                lines.push(format!("{}subgraph L{number}[\"{}\"]", indent(depth), escape(&title)));
                declare(&mut lines, Some(index), depth.saturating_add(1));
                tasks.push(Task::Close(depth));
                let inner = children.get(index).into_iter().flatten().rev();
                tasks.extend(inner.map(|&child| Task::Open(child, depth.saturating_add(1))));
            }
            Task::Close(depth) => lines.push(format!("{}end", indent(depth))),
        }
    }

    let id = |at: usize| ids.get(at).copied().flatten();
    for (edges, arrow) in [(edges, "-->"), (&graph.dotted, "-.->")] {
        for &(from, to) in edges {
            if let (Some(from), Some(to)) = (id(from), id(to)) {
                lines.push(format!("{}b{from} {arrow} b{to}", indent(0)));
            }
        }
    }
    lines.push(String::new());
    lines.join("\n")
}

fn indent(depth: usize) -> String {
    "    ".repeat(depth.min(INDENT).saturating_add(1))
}

/// For a quoted label. A backquote would start Markdown.
pub(crate) fn escape(label: &str) -> String {
    let mut out = String::with_capacity(label.len());
    for c in label.chars() {
        match c {
            '"' => out.push_str("#quot;"),
            '<' => out.push_str("#lt;"),
            '>' => out.push_str("#gt;"),
            '&' => out.push_str("#amp;"),
            '#' => out.push_str("#35;"),
            '`' => out.push_str("#96;"),
            c if c.is_control() => out.push(' '),
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Block, Cfg, CheckKind, Class, Facts, Insn, RegSet, Shape, VecSet};

    const BOUNDS: &str = "_RNvNtCs8xEFJqa6dYS_4core9panicking18panic_bounds_check";

    fn insn(flow: Flow) -> Insn {
        let facts = Facts {
            class: Class::Control,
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

    /// One instruction a block, whose address is the number of the block.
    fn body(blocks: Vec<(Flow, Vec<usize>, bool)>) -> Body {
        let mut cfg = Cfg::default();
        for (address, (flow, next, never_returns)) in (0..).zip(blocks) {
            let first = cfg.insns.len();
            cfg.insns.push(Insn { address, ..insn(flow) });
            cfg.blocks.push(Block { first, end: first + 1, next, before: Vec::new(), never_returns });
        }
        for from in 0..cfg.blocks.len() {
            for to in cfg.blocks[from].next.clone() {
                if let Some(block) = cfg.blocks.get_mut(to) {
                    block.before.push(from);
                }
            }
        }
        Body { cfg, ..Body::default() }
    }

    fn lone(header: usize, blocks: Vec<usize>, parent: Option<usize>) -> Loop {
        Loop { header, blocks, parent, other_entries: Vec::new() }
    }

    fn draw(image: &Image, body: &Body) -> String {
        let function = Function { address: 0, size: 0, name: Some("f".to_owned()) };
        chart(image, &function, body)
    }

    #[test]
    fn loop_with_a_check() {
        let mut one = body(vec![
            (Flow::Next, vec![1], false),
            (Flow::Branch(4), vec![2, 4], false),
            (Flow::Branch(1), vec![1, 3], false),
            (Flow::Return, vec![], false),
            (Flow::LastCall(Some(0x40)), vec![], true),
        ]);
        let check = Check { address: 1, kind: CheckKind::Bounds, name: Some(BOUNDS.to_owned()) };
        one.loops = vec![lone(1, vec![1, 2], None)];
        one.shapes = vec![Shape { copies: 1, checks: vec![check], ..Shape::default() }];
        assert_eq!(
            draw(&Image::default(), &one),
            r#"flowchart TD
    b0(["f"])
    b3(["return"])
    b4[["core::panicking::panic_bounds_check"]]
    subgraph L1["L1: 1 bounds check"]
        b1{"bounds check"}
        b2["code"]
    end
    b0 --> b1
    b1 --> b2
    b2 --> b1
    b2 --> b3
    b1 -.-> b4
"#
        );
    }

    #[test]
    fn inner_loops_are_inside() {
        let mut one = body(vec![
            (Flow::Next, vec![1], false),
            (Flow::Branch(1), vec![1, 2], false),
            (Flow::Branch(0), vec![0, 3], false),
            (Flow::Return, vec![], false),
        ]);
        one.loops = vec![lone(0, vec![0, 1, 2], None), lone(1, vec![1], Some(0))];
        assert_eq!(
            draw(&Image::default(), &one),
            r#"flowchart TD
    b0(["f"])
    b4(["return"])
    subgraph L1["L1"]
        b1["loop"]
        b3["code"]
        subgraph L2["L2"]
            b2["loop"]
        end
    end
    b0 --> b1
    b1 --> b2
    b2 --> b2
    b2 --> b3
    b3 --> b1
    b3 --> b4
"#
        );
    }

    #[test]
    fn branchy_plain_code_is_left_out() {
        let one = body(vec![
            (Flow::Branch(2), vec![1, 2], false),
            (Flow::Jump(3), vec![3], false),
            (Flow::Next, vec![3], false),
            (Flow::Next, vec![4], false),
            (Flow::Return, vec![], false),
        ]);
        assert_eq!(
            draw(&Image::default(), &one),
            "flowchart TD\n    b0([\"f\"])\n    b1([\"return\"])\n    b0 --> b1\n"
        );
    }

    #[test]
    fn calls_and_tail_calls_are_named() {
        let image = Image { names: BTreeMap::from([(0x40, "g<u8>".to_owned())]), ..Image::default() };
        let one = body(vec![(Flow::Call(Some(0x40)), vec![1], false), (Flow::TailCall(Some(0x40)), vec![], false)]);
        assert_eq!(
            draw(&image, &one),
            r#"flowchart TD
    b0(["f"])
    b1["call g#lt;u8#gt;"]
    b2(["tail call g#lt;u8#gt;"])
    b0 --> b1
    b1 --> b2
"#
        );
    }

    #[test]
    fn a_large_graph_keeps_only_the_way() {
        let mut blocks: Vec<_> = (0..70).map(|at| (Flow::Branch(71), vec![at + 1, 71], false)).collect();
        blocks.push((Flow::Return, vec![], false));
        blocks.push((Flow::LastCall(None), vec![], true));
        let mut one = body(blocks);
        one.outside.checks = (0..70).map(|address| Check { address, kind: CheckKind::Other, name: None }).collect();
        assert_eq!(
            draw(&Image::default(), &one),
            "flowchart TD\n    b0([\"f\"])\n    b1([\"return\"])\n    b0 --> b1\n"
        );
    }

    #[test]
    fn a_function_that_never_returns() {
        let image = Image { names: BTreeMap::from([(0x40, "abort".to_owned())]), ..Image::default() };
        let one = body(vec![(Flow::LastCall(Some(0x40)), vec![], true)]);
        assert_eq!(draw(&image, &one), "flowchart TD\n    b0([\"f\"])\n    b1[[\"abort\"]]\n    b0 --> b1\n");
    }

    #[test]
    fn damaged_input() {
        assert_eq!(draw(&Image::default(), &Body::default()), "flowchart TD\n    b0([\"f\"])\n");
        let mut one = body(vec![(Flow::Jump(9), vec![9], false)]);
        one.loops = vec![lone(9, vec![9], Some(0))];
        let text = draw(&Image::default(), &one);
        assert!(text.contains("subgraph L1[\"L1\"]\n    end\n"), "{text}");
    }

    #[test]
    fn labels_are_escaped() {
        assert_eq!(escape("a<b>\"#&`\n"), "a#lt;b#gt;#quot;#35;#amp;#96; ");
    }
}
