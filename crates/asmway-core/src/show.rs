//! One function as nested text.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

use crate::model::{Body, Check, CheckKind, Class, Flow, Function, Image, Insn, Lines, Reg, Shape};
use crate::structure::{self, Node};
use crate::values::{self, Carried, Holder, LoopValues, Turn};
use crate::{describe, names, x86};

/// Deeper code is not indented further, so that a long chain of branches stays readable.
const MAX_INDENT: usize = 24;
/// Where the column with the offsets starts, when the line before it is shorter.
const OFFSET_COLUMN: usize = 56;
/// How many blocks with one way in are searched back for the instruction that set the flags.
const FLAG_BLOCKS: usize = 4;
/// How far `why` follows a value back.
const WHY_LEVELS: usize = 3;

/// How much is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Detail {
    /// Loops, branches, checks, calls and the values that loops carry.
    Outline,
    /// The instructions too.
    Full,
}

#[must_use]
pub fn show(image: &Image, function: &Function, body: &Body, lines: &Lines, detail: Detail) -> String {
    let nodes = structure::of(&body.cfg, &body.loops);
    let values = values::of_loops(&body.cfg, &body.loops);
    Printer::new(image, function, body, lines, detail).print(&nodes, &values)
}

/// Where the values come from that the instruction at `address` reads. `None`: no instruction starts there.
#[must_use]
pub fn why(image: &Image, function: &Function, body: &Body, lines: &Lines, address: u64) -> Option<String> {
    let at = body.cfg.insns.binary_search_by_key(&address, |insn| insn.address).ok()?;
    let insn = body.cfg.insns.get(at)?;
    let printer = Printer::new(image, function, body, lines, Detail::Full);
    let mut first = printer.with_offset(printer.text(insn), address);
    if let Some(source) = source(lines, address) {
        first.push_str("  ");
        first.push_str(&source);
    }
    let mut out = vec![first];
    printer.origins_of(at, 1, &mut BTreeSet::new(), &mut out);
    Some(joined(&out))
}

fn joined(lines: &[String]) -> String {
    let mut text = lines.join("\n");
    text.push('\n');
    text
}

fn indented(depth: usize, text: &str) -> String {
    format!("{:width$}{text}", "", width = depth.min(MAX_INDENT) * 2)
}

/// What is still to be printed. A list of its own, because the input decides how deep the nodes go.
enum Task<'n> {
    Node(&'n Node, usize),
    Line(String),
    Else(usize),
    /// `silent`: how many instructions each arm has that the outline does not show.
    EndIf {
        depth: usize,
        negated: String,
        silent: [usize; 2],
    },
}

/// An `if` whose arms are being printed, by the indexes of its lines.
struct OpenIf {
    head: usize,
    other: Option<usize>,
}

struct Printer<'a> {
    image: &'a Image,
    function: &'a Function,
    body: &'a Body,
    lines: &'a Lines,
    detail: Detail,
    /// Of the blocks that a `goto` goes to.
    labels: BTreeMap<usize, String>,
    /// The same by the address of the first instruction.
    addresses: BTreeMap<u64, String>,
    /// By the address of the branch.
    checks: BTreeMap<u64, &'a Check>,
    out: Vec<String>,
    /// The source line that was said last.
    current: Option<String>,
}

impl<'a> Printer<'a> {
    fn new(image: &'a Image, function: &'a Function, body: &'a Body, lines: &'a Lines, detail: Detail) -> Self {
        let checks = body
            .shapes
            .iter()
            .chain(std::iter::once(&body.outside))
            .flat_map(|shape| &shape.checks)
            .map(|check| (check.address, check))
            .collect();
        Self {
            image,
            function,
            body,
            lines,
            detail,
            labels: BTreeMap::new(),
            addresses: BTreeMap::new(),
            checks,
            out: Vec::new(),
            current: None,
        }
    }

    fn print(mut self, nodes: &[Node], values: &[LoopValues]) -> String {
        self.label(nodes);
        let name = self.function.name.as_deref().map_or_else(|| "function".to_owned(), names::display);
        let mut head = format!("{name}  {}", count(self.body.cfg.insns.len(), "instruction"));
        if !self.body.loops.is_empty() {
            head.push_str(", ");
            head.push_str(&count(self.body.loops.len(), "loop"));
        }
        self.out.push(head);

        let main = main_loop(self.body);
        let mut tasks: Vec<Task<'_>> = nodes.iter().rev().map(|node| Task::Node(node, 1)).collect();
        let mut open: Vec<OpenIf> = Vec::new();
        while let Some(task) = tasks.pop() {
            match task {
                Task::Line(line) => self.out.push(line),
                Task::Else(depth) => {
                    if let Some(one) = open.last_mut() {
                        one.other = Some(self.out.len());
                        self.out.push(indented(depth, "else"));
                    }
                }
                Task::EndIf { depth, negated, silent } => {
                    if let Some(one) = open.pop() {
                        self.close(&one, depth, &negated, silent);
                    }
                }
                Task::Node(node, depth) => match node {
                    Node::Block(block) => self.block(*block, depth),
                    Node::Loop { index, body } => {
                        self.loop_head(*index, main == Some(*index), values.get(*index), depth);
                        tasks.extend(body.iter().rev().map(|node| Task::Node(node, depth + 1)));
                    }
                    Node::If { block, taken, other } => {
                        let (yes, no) = self.condition(*block);
                        let offset = self.last(*block).map(|insn| insn.address);
                        if let Some(word) = self.way_out(taken) {
                            self.push_at(depth, &format!("{word} if {yes}"), offset);
                            tasks.extend(other.iter().rev().map(|node| Task::Node(node, depth)));
                        } else if let Some(word) = self.way_out(other) {
                            self.push_at(depth, &format!("{word} if {no}"), offset);
                            tasks.extend(taken.iter().rev().map(|node| Task::Node(node, depth)));
                        } else {
                            open.push(OpenIf { head: self.out.len(), other: None });
                            self.push_at(depth, &format!("if {yes}"), offset);
                            let silent = [self.silent_insns(taken), self.silent_insns(other)];
                            tasks.push(Task::EndIf { depth, negated: no, silent });
                            tasks.extend(other.iter().rev().map(|node| Task::Node(node, depth + 1)));
                            tasks.push(Task::Else(depth));
                            tasks.extend(taken.iter().rev().map(|node| Task::Node(node, depth + 1)));
                        }
                    }
                    Node::Check { block } => self.check(*block, depth),
                    Node::Switch { block, arms } => {
                        let offset = self.last(*block).map(|insn| insn.address);
                        self.push_at(depth, &format!("switch, {}", count(arms.len(), "arm")), offset);
                        for (number, arm) in arms.iter().enumerate().rev() {
                            tasks.extend(arm.iter().rev().map(|node| Task::Node(node, depth + 2)));
                            tasks.push(Task::Line(indented(depth + 1, &format!("arm {}", number + 1))));
                        }
                    }
                    Node::Leave => self.out.push(indented(depth, "leave")),
                    Node::Again => self.out.push(indented(depth, "next turn")),
                    Node::Goto(block) => {
                        let line = format!("goto {}", self.label_of(*block));
                        self.out.push(indented(depth, &line));
                    }
                    Node::Return => self.out.push(indented(depth, "return")),
                },
            }
        }
        if self.detail == Detail::Outline { joined(&folded(self.out)) } else { joined(&self.out) }
    }

    /// Takes away what an `if` does not need: an empty arm, or all of it.
    fn close(&mut self, one: &OpenIf, depth: usize, negated: &str, silent: [usize; 2]) {
        let Some(other) = one.other else { return };
        let then_empty = other == one.head + 1;
        let else_empty = self.out.len() == other + 1;
        if else_empty && then_empty && self.detail == Detail::Outline && silent != [0, 0] {
            self.out.truncate(other);
            if let Some(head) = self.out.get_mut(one.head) {
                *head = match silent {
                    [0, other] => indented(depth, &format!("if {negated}: {}", count(other, "instruction"))),
                    [taken, 0] => format!("{head}: {}", count(taken, "instruction")),
                    [taken, other] => format!("{head}: {}, else {other}", count(taken, "instruction")),
                };
            }
        } else if else_empty {
            self.out.truncate(if then_empty { one.head } else { other });
        } else if then_empty {
            let offset = self.out.get(one.head).and_then(|line| line.rsplit_once(" @")).map(|(_, hex)| hex.to_owned());
            let mut head = indented(depth, &format!("if {negated}"));
            if let Some(hex) = offset {
                head = format!("{head:<OFFSET_COLUMN$} @{hex}");
            }
            if let Some(slot) = self.out.get_mut(one.head) {
                *slot = head;
            }
            if other < self.out.len() {
                self.out.remove(other);
            }
        }
    }

    fn label(&mut self, nodes: &[Node]) {
        let mut targets = BTreeSet::new();
        let mut left: Vec<&Node> = nodes.iter().collect();
        while let Some(node) = left.pop() {
            match node {
                Node::Goto(block) => {
                    targets.insert(*block);
                }
                Node::Loop { body, .. } => left.extend(body),
                Node::If { taken, other, .. } => left.extend(taken.iter().chain(other)),
                Node::Switch { arms, .. } => left.extend(arms.iter().flatten()),
                Node::Block(_) | Node::Check { .. } | Node::Leave | Node::Again | Node::Return => {}
            }
        }
        for (number, block) in targets.into_iter().enumerate() {
            let label = format!("b{}", number + 1);
            if let Some(insn) = self.body.cfg.insns_of(block).first() {
                self.addresses.insert(insn.address, label.clone());
            }
            self.labels.insert(block, label);
        }
    }

    fn label_of(&self, block: usize) -> &str {
        self.labels.get(&block).map_or("?", String::as_str)
    }

    fn last(&self, block: usize) -> Option<&'a Insn> {
        self.body.cfg.insns_of(block).last()
    }

    fn text(&self, insn: &Insn) -> String {
        x86::text(self.image, self.function, insn, &self.addresses)
    }

    fn with_offset(&self, line: String, address: u64) -> String {
        format!("{line:<OFFSET_COLUMN$} @{:x}", address.wrapping_sub(self.function.address))
    }

    /// A line of the structure, with the offset of its instruction in full detail.
    fn push_at(&mut self, depth: usize, text: &str, address: Option<u64>) {
        let line = indented(depth, text);
        let line = match address {
            Some(address) if self.detail == Detail::Full => self.with_offset(line, address),
            _ => line,
        };
        self.out.push(line);
    }

    /// The word for an arm that only goes somewhere else.
    fn way_out(&self, arm: &[Node]) -> Option<String> {
        let (last, before) = arm.split_last()?;
        if !before.iter().all(|node| matches!(node, Node::Block(block) if self.is_silent(*block))) {
            return None;
        }
        match last {
            Node::Leave => Some("leave".to_owned()),
            Node::Again => Some("next turn".to_owned()),
            Node::Return => Some("return".to_owned()),
            Node::Goto(block) => Some(format!("goto {}", self.label_of(*block))),
            _ => None,
        }
    }

    /// The instructions of an arm without the jumps that the structure says already.
    fn silent_insns(&self, arm: &[Node]) -> usize {
        let of = |node: &Node| match node {
            Node::Block(block) => {
                let insns = self.body.cfg.insns_of(*block).iter();
                insns.filter(|insn| matches!(insn.flow, Flow::Next) && insn.facts.class != Class::Nothing).count()
            }
            _ => 0,
        };
        arm.iter().map(of).sum()
    }

    /// Stores of the block that are not to the stack.
    fn stores(&self, block: usize) -> usize {
        let insns = self.body.cfg.insns_of(block).iter();
        insns.filter(|insn| insn.facts.mem.is_some_and(|mem| mem.write && mem.base != Some(Reg::SP))).count()
    }

    /// The block prints no line.
    fn is_silent(&self, block: usize) -> bool {
        !self.labels.contains_key(&block)
            && (self.detail == Detail::Full || self.stores(block) == 0)
            && self.body.cfg.insns_of(block).iter().all(|insn| match insn.flow {
                Flow::Jump(_) | Flow::Branch(_) | Flow::Return => true,
                Flow::Call(_) | Flow::LastCall(_) | Flow::TailCall(_) | Flow::TailBranch(_) => false,
                Flow::Next | Flow::Switch(_) | Flow::Stop => self.detail == Detail::Outline,
            })
    }

    fn block(&mut self, block: usize, depth: usize) {
        if let Some(label) = self.labels.get(&block) {
            self.out.push(indented(depth, &format!("{label}:")));
        }
        let body = self.body;
        if self.detail == Detail::Outline && self.stores(block) > 0 {
            self.out.push(indented(depth, &count(self.stores(block), "store")));
        }
        for insn in body.cfg.insns_of(block) {
            let full = self.detail == Detail::Full;
            match insn.flow {
                Flow::Jump(_) | Flow::Branch(_) | Flow::Return => continue,
                Flow::Next | Flow::Switch(_) | Flow::Stop if !full => continue,
                _ => {}
            }
            if full {
                let here = source(self.lines, insn.address);
                if here.is_some() && here != self.current {
                    if let Some(here) = &here {
                        self.out.push(indented(depth, &format!("; {here}")));
                    }
                    self.current = here;
                }
            }
            let line = match insn.flow {
                Flow::TailCall(target) => format!("tail call: {}", self.callee(target)),
                Flow::TailBranch(target) => {
                    let (yes, _) = self.condition(block);
                    format!("tail call: {} if {yes}", self.callee(Some(target)))
                }
                Flow::Call(target) if !full => format!("call: {}", self.callee(target)),
                Flow::LastCall(target) if !full => format!("call: {} (does not return)", self.callee(target)),
                _ => self.text(insn),
            };
            self.push_at(depth, &line, Some(insn.address));
        }
    }

    fn callee(&self, target: Option<u64>) -> String {
        match target {
            Some(address) => {
                self.image.name_at(address).map_or_else(|| "a function without a name".to_owned(), names::display)
            }
            None => "through a register or memory".to_owned(),
        }
    }

    fn check(&mut self, block: usize, depth: usize) {
        let Some(branch) = self.last(block) else { return };
        let found = self.checks.get(&branch.address).copied();
        let kind = found.map_or("panic", |check| check_word(check.kind));
        let name = found.and_then(|check| check.name.as_deref()).map(names::display);
        let what = name.map_or_else(|| kind.to_owned(), |name| format!("{kind}, {name}"));
        let line = if self.detail == Detail::Full {
            let (yes, no) = self.condition(block);
            let cfg = &self.body.cfg;
            let jumps_to_panic = cfg.blocks.get(block).is_some_and(|here| {
                here.next.iter().any(|&next| {
                    cfg.blocks.get(next).is_some_and(|b| b.never_returns)
                        && cfg.insns_of(next).first().is_some_and(|i| branch.flow == Flow::Branch(i.address))
                })
            });
            format!("check if {}: {what}", if jumps_to_panic { yes } else { no })
        } else {
            format!("check: {what}")
        };
        self.push_at(depth, &line, Some(branch.address));
    }

    /// When the branch at the end of the block jumps, and when it does not.
    fn condition(&self, block: usize) -> (String, String) {
        let cfg = &self.body.cfg;
        let jump = self.last(block).map(|insn| self.text(insn)).unwrap_or_default();
        let setter = self.flags_before(block, cfg.blocks.get(block).map_or(0, |b| b.end.saturating_sub(1)));
        let setter = setter.and_then(|at| cfg.insns.get(at)).map(|insn| self.text(insn));
        condition(mnemonic(&jump), setter.as_deref())
    }

    /// The instruction that set the flags which the instruction `at` of `block` reads.
    fn flags_before(&self, mut block: usize, mut at: usize) -> Option<usize> {
        let cfg = &self.body.cfg;
        for _ in 0..FLAG_BLOCKS {
            let here = cfg.blocks.get(block)?;
            for index in (here.first..at).rev() {
                let insn = cfg.insns.get(index)?;
                if matches!(insn.flow, Flow::Call(_)) {
                    return None;
                }
                if sets_flags(mnemonic(&self.text(insn))) {
                    return Some(index);
                }
            }
            let &[before] = here.before.as_slice() else { return None };
            block = before;
            at = cfg.blocks.get(block)?.end;
        }
        None
    }

    fn loop_head(&mut self, index: usize, main: bool, values: Option<&LoopValues>, depth: usize) {
        let header = self.body.loops.get(index).map(|one| one.header);
        let address = header.and_then(|block| self.body.cfg.insns_of(block).first()).map(|insn| insn.address);
        let mut line = if main { "loop main".to_owned() } else { "loop".to_owned() };
        let shape = self.body.shapes.get(index).map(describe::shape).unwrap_or_default();
        let from = address.and_then(|address| source(self.lines, address));
        for part in [shape, format!("L{}", index + 1), from.clone().unwrap_or_default()] {
            if !part.is_empty() {
                line.push_str("  ");
                line.push_str(&part);
            }
        }
        self.current = from;
        self.push_at(depth, &line, address);
        let Some(values) = values else { return };
        let carried: Vec<String> = values.carried.iter().map(|one| self.carried(one)).collect();
        if !carried.is_empty() {
            self.out.push(indented(depth + 1, &format!("carried: {}", carried.join(", "))));
        }
    }

    fn carried(&self, carried: &Carried) -> String {
        match &carried.turn {
            Turn::Step(by) => format!("{} {by:+}", holder_name(carried.holder, 0)),
            Turn::Chain(chain) => {
                let insns: Vec<&Insn> = chain.iter().filter_map(|&at| self.body.cfg.insns.get(at)).collect();
                let packed = insns.iter().map(|insn| insn.facts.packed).max().unwrap_or(0);
                let mut kinds: Vec<String> = Vec::new();
                for insn in insns {
                    let text = self.text(insn);
                    let kind = mnemonic(&text);
                    if !kind.is_empty() && kinds.len() < 4 && !kinds.iter().any(|k| k == kind) {
                        kinds.push(kind.to_owned());
                    }
                }
                let how = if chain.len() > 1 { " in a chain" } else { "" };
                let kinds = if kinds.is_empty() { String::new() } else { format!(" ({})", kinds.join(", ")) };
                let name = holder_name(carried.holder, packed);
                format!("{name} through {}{how}{kinds}", count(chain.len(), "instruction"))
            }
        }
    }

    /// The lines of `why` for what the instruction `at` reads. `level` never passes `WHY_LEVELS`.
    fn origins_of(&self, at: usize, level: usize, seen: &mut BTreeSet<usize>, out: &mut Vec<String>) {
        let cfg = &self.body.cfg;
        let Some(insn) = cfg.insns.get(at) else { return };
        let mut read: Vec<(String, Vec<Option<usize>>)> = Vec::new();
        if matches!(insn.flow, Flow::Branch(_) | Flow::TailBranch(_))
            && let Some(block) = self.block_of(at)
            && let Some(setter) = self.flags_before(block, at)
        {
            read.push(("flags".to_owned(), vec![Some(setter)]));
        }
        // rsp is left out: every push and call would be in the answer.
        for reg in (0..16).map(Reg).filter(|&reg| reg != Reg::SP && insn.facts.reads.has(reg)) {
            let holder = Holder::General(reg);
            read.push((holder_name(holder, 0), values::origins(cfg, at, holder)));
        }
        for number in (0..32).filter(|&number| insn.facts.vectors_read.has(number)) {
            let holder = Holder::Vector(number);
            read.push((holder_name(holder, insn.facts.packed), values::origins(cfg, at, holder)));
        }
        for (name, origins) in read {
            for origin in origins {
                let found = origin.and_then(|from| cfg.insns.get(from).map(|writer| (from, writer)));
                let Some((from, writer)) = found else {
                    out.push(indented(level, &format!("{name}: from the start of the function")));
                    continue;
                };
                let value = indented(level, &format!("{name}: {}", self.text(writer)));
                let mut line = self.with_offset(value, writer.address);
                if let Some(number) = self.earlier_turn(from, at) {
                    line.push_str(&format!("  from the last turn of L{number}"));
                }
                let further = level < WHY_LEVELS;
                let again = further && !seen.insert(from);
                if again {
                    line.push_str("  (see above)");
                }
                out.push(line);
                if further && !again {
                    self.origins_of(from, level + 1, seen, out);
                }
            }
        }
    }

    fn block_of(&self, at: usize) -> Option<usize> {
        self.body.cfg.blocks.iter().position(|block| (block.first..block.end).contains(&at))
    }

    /// The number of the loop whose earlier turn the value of `from` comes from, when the instruction `at` reads it.
    fn earlier_turn(&self, from: usize, at: usize) -> Option<usize> {
        let (writer, reader) = (self.block_of(from)?, self.block_of(at)?);
        let (index, around) = self
            .body
            .loops
            .iter()
            .enumerate()
            .filter(|(_, one)| one.blocks.contains(&writer) && one.blocks.contains(&reader))
            .min_by_key(|(_, one)| one.blocks.len())?;
        if writer == reader && from < at {
            return None;
        }
        // In the same turn there is a path from the writer to the reader that does not pass the header.
        let mut seen = BTreeSet::new();
        let mut left = vec![writer];
        while let Some(block) = left.pop() {
            for &next in self.body.cfg.blocks.get(block).map(|b| b.next.as_slice()).unwrap_or_default() {
                if next != around.header && seen.insert(next) {
                    if next == reader {
                        return None;
                    }
                    left.push(next);
                }
            }
        }
        Some(index + 1)
    }
}

/// Says a repeated check or call once.
fn folded(lines: Vec<String>) -> Vec<String> {
    let mut runs: Vec<(String, usize)> = Vec::new();
    for line in lines {
        let repeats = line.trim_start().starts_with("check: ") || line.trim_start().starts_with("call: ");
        match runs.last_mut() {
            Some((last, times)) if repeats && *last == line => *times += 1,
            _ => runs.push((line, 1)),
        }
    }
    runs.into_iter().map(|(line, times)| if times > 1 { format!("{line}  ({times} times)") } else { line }).collect()
}

fn count(number: usize, what: &str) -> String {
    format!("{number} {what}{}", if number == 1 { "" } else { "s" })
}

/// The outermost loop with the most work: how far a turn of it or of a loop in it gets, then how wide, then how long.
fn main_loop(body: &Body) -> Option<usize> {
    let work = |shape: &Shape| {
        let guess = u64::from(shape.copies.max(1)) * u64::from(shape.packed.max(4));
        (shape.stride.unwrap_or(guess), shape.packed, shape.insns)
    };
    let mut best = BTreeMap::new();
    for (index, shape) in body.shapes.iter().enumerate() {
        let mut outer = index;
        // Bounded, so that parents that go in a circle end.
        for _ in 0..body.loops.len() {
            match body.loops.get(outer).and_then(|one| one.parent) {
                Some(parent) => outer = parent,
                None => break,
            }
        }
        let slot = best.entry(outer).or_insert_with(|| work(shape));
        *slot = (*slot).max(work(shape));
    }
    best.into_iter().max_by_key(|&(index, work)| (work, Reverse(index))).map(|(index, _)| index)
}

/// `file:line` of the outermost frame that is not in a library.
fn source(lines: &Lines, address: u64) -> Option<String> {
    let frames = lines.at(address);
    let path = |file: Option<usize>| file.and_then(|file| lines.files.get(file));
    let is_user = |file: &String| {
        let file = file.replace('\\', "/");
        !["/rustc/", "/rustlib/", "/.cargo/registry/"].iter().any(|part| file.contains(part))
    };
    let frame = frames.iter().rev().find(|frame| path(frame.file).is_some_and(is_user)).or_else(|| frames.last())?;
    let file = path(frame.file)?;
    let name = file.rsplit(['/', '\\']).next().unwrap_or(file);
    (frame.line > 0).then(|| format!("{name}:{}", frame.line))
}

fn check_word(kind: CheckKind) -> &'static str {
    match kind {
        CheckKind::Bounds => "bounds",
        CheckKind::Slice => "slice",
        CheckKind::Unwrap => "unwrap",
        CheckKind::Arithmetic => "arithmetic",
        CheckKind::Allocation => "allocation",
        CheckKind::Other => "panic",
    }
}

/// `packed` picks the width of a vector register.
fn holder_name(holder: Holder, packed: u8) -> String {
    match holder {
        Holder::General(reg) => {
            const NAMES: [&str; 16] = [
                "rax", "rcx", "rdx", "rbx", "rsp", "rbp", "rsi", "rdi", "r8", "r9", "r10", "r11", "r12", "r13", "r14",
                "r15",
            ];
            NAMES.get(usize::from(reg.0)).map_or_else(|| format!("r{}", reg.0), |name| (*name).to_owned())
        }
        Holder::Vector(number) => {
            let width = match packed {
                64 => 'z',
                32 => 'y',
                _ => 'x',
            };
            format!("{width}mm{number}")
        }
    }
}

/// The mnemonic of an instruction in Intel syntax, past a `lock` or other prefix.
fn mnemonic(text: &str) -> &str {
    let prefixes = ["lock", "bnd", "notrack", "rep", "repe", "repne"];
    text.split_whitespace().find(|word| !prefixes.contains(word)).unwrap_or_default()
}

fn sets_flags(mnemonic: &str) -> bool {
    matches!(
        mnemonic,
        "cmp"
            | "test"
            | "add"
            | "sub"
            | "and"
            | "or"
            | "xor"
            | "inc"
            | "dec"
            | "neg"
            | "adc"
            | "sbb"
            | "shl"
            | "shr"
            | "sar"
            | "sal"
            | "bt"
            | "bts"
            | "btr"
            | "btc"
            | "bsf"
            | "bsr"
            | "tzcnt"
            | "lzcnt"
            | "popcnt"
            | "andn"
            | "blsr"
            | "blsi"
            | "blsmsk"
            | "bzhi"
            | "imul"
            | "mul"
            | "xadd"
            | "cmpxchg"
            | "ptest"
            | "vptest"
            | "comiss"
            | "comisd"
            | "ucomiss"
            | "ucomisd"
            | "vcomiss"
            | "vcomisd"
            | "vucomiss"
            | "vucomisd"
    ) || mnemonic.starts_with("kortest")
        || mnemonic.starts_with("ktest")
}

/// When a jump is taken and when it is not, from its mnemonic and the instruction that set the flags.
fn condition(jump: &str, setter: Option<&str>) -> (String, String) {
    // The comparison of the jump, the opposite one, and whether it reads the numbers as signed.
    let relation = match jump {
        "je" | "jz" => Some(("==", "!=", false)),
        "jne" | "jnz" => Some(("!=", "==", false)),
        "jb" | "jc" | "jnae" => Some(("<", ">=", false)),
        "jae" | "jnb" | "jnc" => Some((">=", "<", false)),
        "jbe" | "jna" => Some(("<=", ">", false)),
        "ja" | "jnbe" => Some((">", "<=", false)),
        "jl" | "jnge" => Some(("<", ">=", true)),
        "jge" | "jnl" => Some((">=", "<", true)),
        "jle" | "jng" => Some(("<=", ">", true)),
        "jg" | "jnle" => Some((">", "<=", true)),
        "js" => Some(("< 0", ">= 0", false)),
        "jns" => Some((">= 0", "< 0", false)),
        _ => None,
    };
    let Some(setter) = setter else { return (jump.to_owned(), format!("not {jump}")) };
    let fallback = || (format!("{jump} after `{setter}`"), format!("not {jump} after `{setter}`"));
    let Some((yes, no, signed)) = relation else { return fallback() };
    let kind = mnemonic(setter);
    let operands = setter.split_once(kind).map_or("", |(_, rest)| rest);
    let mut operands = operands.split(',').map(str::trim);
    let (Some(a), b) = (operands.next(), operands.next()) else { return fallback() };
    let sign = yes.ends_with(" 0");
    let equality = matches!(yes, "==" | "!=");
    let note = if signed { " (signed)" } else { "" };
    let both = |left: &str, right: &str| (format!("{left} {yes} {right}{note}"), format!("{left} {no} {right}{note}"));
    match (kind, b) {
        (
            "cmp" | "comiss" | "comisd" | "ucomiss" | "ucomisd" | "vcomiss" | "vcomisd" | "vucomiss" | "vucomisd",
            Some(b),
        ) => {
            if sign {
                (format!("{a} - {b} {yes}"), format!("{a} - {b} {no}"))
            } else {
                both(a, b)
            }
        }
        // `test` clears the carry and the overflow, so these compare the result with 0.
        ("test", Some(b)) => {
            let value = if a == b { a.to_owned() } else { format!("{a} & {b}") };
            if sign {
                (format!("{value} {yes}"), format!("{value} {no}"))
            } else if equality || signed {
                both(&value, "0")
            } else {
                fallback()
            }
        }
        ("add" | "sub" | "and" | "or" | "xor" | "inc" | "dec" | "neg" | "shl" | "shr" | "sar", _)
            if sign || equality =>
        {
            let after = |relation: &str| {
                let zero = if sign { "" } else { " 0" };
                format!("{a} {relation}{zero} (after `{setter}`)")
            };
            (after(yes), after(no))
        }
        // The borrow of a subtraction is the unsigned comparison of what it started with.
        ("sub", Some(b)) if !signed => {
            let (yes, no) = both(a, b);
            (format!("{yes} (before `{setter}`)"), format!("{no} (before `{setter}`)"))
        }
        _ => fallback(),
    }
}

#[cfg(test)]
mod tests {
    use iced_x86::code_asm::{CodeAssembler, rax, rcx};

    use super::*;
    use crate::model::{Frame, LineRange, Loop, Segment};

    fn pair(yes: &str, no: &str) -> (String, String) {
        (yes.to_owned(), no.to_owned())
    }

    #[test]
    fn conditions_from_the_flag_setting_instruction() {
        assert_eq!(condition("je", Some("cmp rdx,0")), pair("rdx == 0", "rdx != 0"));
        assert_eq!(condition("jb", Some("cmp rax, rcx")), pair("rax < rcx", "rax >= rcx"));
        assert_eq!(condition("jg", Some("cmp eax,5")), pair("eax > 5 (signed)", "eax <= 5 (signed)"));
        assert_eq!(condition("jne", Some("test rdx,rdx")), pair("rdx != 0", "rdx == 0"));
        assert_eq!(condition("je", Some("test al,1")), pair("al & 1 == 0", "al & 1 != 0"));
        assert_eq!(condition("js", Some("test rax,rax")), pair("rax < 0", "rax >= 0"));
        assert_eq!(condition("jne", Some("dec rcx")), pair("rcx != 0 (after `dec rcx`)", "rcx == 0 (after `dec rcx`)"));
        assert_eq!(
            condition("jb", Some("sub rax,8")),
            pair("rax < 8 (before `sub rax,8`)", "rax >= 8 (before `sub rax,8`)")
        );
    }

    #[test]
    fn conditions_that_cannot_be_put_in_words() {
        assert_eq!(condition("jp", Some("cmp a,b")), pair("jp after `cmp a,b`", "not jp after `cmp a,b`"));
        assert_eq!(condition("je", None), pair("je", "not je"));
        assert_eq!(condition("", Some("")), pair(" after ``", "not  after ``"));
    }

    #[test]
    fn repeated_checks_are_said_once() {
        let lines = ["  check: bounds", "  check: bounds", "  leave", "  leave"].map(str::to_owned).to_vec();
        assert_eq!(folded(lines), ["  check: bounds  (2 times)", "  leave", "  leave"]);
    }

    #[test]
    fn the_main_loop_is_the_outer_one_around_the_widest_work() {
        let one = |parent| Loop { header: 0, blocks: Vec::new(), parent, other_entries: Vec::new() };
        let shape = |stride| Shape { stride: Some(stride), ..Shape::default() };
        let body = Body {
            loops: vec![one(None), one(None), one(Some(1))],
            shapes: vec![shape(16), shape(1), shape(128)],
            ..Body::default()
        };
        assert_eq!(main_loop(&body), Some(1));
        assert_eq!(main_loop(&Body::default()), None);
        let circle = Body { loops: vec![one(Some(0))], shapes: vec![shape(4)], ..Body::default() };
        assert_eq!(main_loop(&circle), Some(0));
    }

    #[test]
    fn source_is_the_outermost_frame_of_the_user() {
        let frame = |file, line| Frame { file: Some(file), line, function: None };
        let lines = Lines {
            ranges: vec![LineRange { address: 0x10, end: 0x20, frames: vec![frame(0, 3), frame(1, 7), frame(0, 9)] }],
            files: vec!["/rustc/abc/library/core/src/iter.rs".to_owned(), "C:\\work\\sum.rs".to_owned()],
            functions: Vec::new(),
        };
        assert_eq!(source(&lines, 0x10), Some("sum.rs:7".to_owned()));
        assert_eq!(source(&lines, 0x20), None);
    }

    fn built(assemble: impl FnOnce(&mut CodeAssembler)) -> (Image, Function, Body) {
        let mut code = CodeAssembler::new(64).unwrap();
        assemble(&mut code);
        let bytes = code.assemble(0x1000).unwrap();
        let function = Function { address: 0x1000, size: bytes.len() as u64, name: Some("kernel".to_owned()) };
        let segment = Segment { address: 0x1000, bytes, executable: true, writable: false };
        let image = Image { segments: vec![segment], ..Image::default() };
        let body = crate::diff::body(&image, &function);
        (image, function, body)
    }

    #[test]
    fn a_tree_is_printed_in_order() {
        let (image, function, body) = built(|a| {
            a.ret().unwrap();
        });
        let lines = Lines::default();
        let printer = Printer::new(&image, &function, &body, &lines, Detail::Outline);
        let nodes = [Node::Switch { block: 0, arms: vec![vec![Node::Goto(0)], vec![Node::Block(0), Node::Return]] }];
        assert_eq!(
            printer.print(&nodes, &[]),
            "kernel  1 instruction\n  switch, 2 arms\n    arm 1\n      goto b1\n    arm 2\n      b1:\n      return\n"
        );
    }

    #[test]
    fn why_needs_the_start_of_an_instruction() {
        let (image, function, body) = built(|a| {
            a.mov(rax, rcx).unwrap();
            a.ret().unwrap();
        });
        let lines = Lines::default();
        assert_eq!(why(&image, &function, &body, &lines, 0x1001), None);
        assert_eq!(why(&image, &function, &body, &lines, 0), None);
        assert!(why(&image, &function, &body, &lines, 0x1000).is_some_and(|text| text.contains("@0")));
    }

    #[test]
    fn nothing_decoded_is_only_the_head() {
        let (image, function) = (Image::default(), Function { address: 0, size: 0, name: None });
        let text = show(&image, &function, &Body::default(), &Lines::default(), Detail::Full);
        assert_eq!(text, "function  0 instructions\n");
    }
}
