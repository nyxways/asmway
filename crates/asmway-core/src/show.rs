//! One function as nested text.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

use crate::fields::{Fields, beside};
use crate::given::Label;
use crate::model::{Arch, Body, Check, CheckKind, Class, Flow, Function, Image, Insn, Lines, Mem, Reg, Shape};
use crate::reasons::{file_line, innermost_user, located, named_frames};
use crate::run::profile::FEW;
use crate::run::shares::Profile;
use crate::structure::{self, Node};
use crate::values::{self, Carried, Holder, LoopValues, Turn};
use crate::{describe, isa, names};

/// Deeper code is not indented further, so that a long chain of branches stays readable.
const MAX_INDENT: usize = 24;
/// Where the column with the offsets starts, when the line before it is shorter.
const OFFSET_COLUMN: usize = 56;
/// How many blocks with one way in are searched back for the instruction that set the flags.
const FLAG_BLOCKS: usize = 4;
/// How far `why` follows a value back.
const WHY_LEVELS: usize = 3;
/// Loops and arms with less than one part in this many of the time of the function are cold.
const COLD: u128 = 20;
/// The longest run of lines that is said once when it repeats.
const REPEATED_LINES: usize = 6;
/// How many memory operands of a loop are named.
const OPERANDS: usize = 6;
/// How many fields of one of them.
const FIELDS: usize = 3;

/// How much is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Detail {
    /// Loops, branches, checks, calls and the values that loops carry.
    Outline,
    /// The instructions too.
    Full,
}

#[must_use]
pub fn show(image: &Image, function: &Function, body: &Body, lines: &Lines, fields: &Fields, detail: Detail) -> String {
    with_profile(image, function, body, lines, fields, detail, None)
}

/// What `show` takes from a profile.
#[derive(Debug, Clone, Copy)]
pub struct Time<'a> {
    pub profile: &'a Profile,
    /// Leaves out the loops and arms that take less than one part in `COLD` of the time of the function.
    pub hot: bool,
}

/// `show`, with the share of the time beside loops, the arms of branches and, in full detail, instructions.
#[must_use]
pub fn with_profile(
    image: &Image,
    function: &Function,
    body: &Body,
    lines: &Lines,
    fields: &Fields,
    detail: Detail,
    time: Option<Time<'_>>,
) -> String {
    let nodes = structure::of(&body.cfg, &body.loops);
    let values = values::of_loops(&body.cfg, &body.loops);
    let mut printer = Printer::new(image, function, body, lines, fields, detail);
    printer.profile = time.map(|time| time.profile);
    printer.cold_below = time.filter(|time| time.hot).and_then(|time| {
        let all = time.profile.samples_of_blocks(&body.cfg, 0..body.cfg.blocks.len())?;
        (all >= FEW).then_some(all / COLD)
    });
    let few = time.is_some_and(|time| time.hot && time.profile.same_build) && printer.cold_below.is_none();
    let note = if few { "Too few samples in this function to leave anything out.\n" } else { "" };
    format!("{note}{}", printer.print(&nodes, &values))
}

/// Where the values come from that the instruction at `address` reads. `None`: no instruction starts there.
#[must_use]
pub fn why(
    image: &Image,
    function: &Function,
    body: &Body,
    lines: &Lines,
    fields: &Fields,
    address: u64,
) -> Option<String> {
    let at = body.cfg.insns.binary_search_by_key(&address, |insn| insn.address).ok()?;
    let insn = body.cfg.insns.get(at)?;
    let printer = Printer::new(image, function, body, lines, fields, Detail::Full);
    let mut first = printer.with_offset(printer.said(insn), address);
    if let Some(source) = source(lines, address) {
        first.push_str("  ");
        first.push_str(&source);
    }
    let mut out = vec![first];
    printer.origins_of(at, 1, &mut BTreeSet::new(), &mut out);
    printer.name_slots(&mut out);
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
    Else(usize, Option<String>),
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
    /// The shares of the time in its two arms.
    shares: [Option<String>; 2],
}

struct Printer<'a> {
    image: &'a Image,
    function: &'a Function,
    body: &'a Body,
    lines: &'a Lines,
    fields: &'a Fields,
    detail: Detail,
    /// The samples that the shares are of.
    profile: Option<&'a Profile>,
    /// A part with fewer samples is left out.
    cold_below: Option<u128>,
    /// Of the blocks that a `goto` goes to.
    labels: BTreeMap<usize, String>,
    /// The same by the address of the first instruction.
    addresses: BTreeMap<u64, String>,
    /// By the address of the branch.
    checks: BTreeMap<u64, &'a Check>,
    out: Vec<String>,
    /// The source line that was said last.
    current: Option<String>,
    /// The number of lines and the depth right after the last tail call: a `return` there says nothing.
    tail: Option<(usize, usize)>,
}

impl<'a> Printer<'a> {
    fn new(
        image: &'a Image,
        function: &'a Function,
        body: &'a Body,
        lines: &'a Lines,
        fields: &'a Fields,
        detail: Detail,
    ) -> Self {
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
            fields,
            detail,
            profile: None,
            cold_below: None,
            labels: BTreeMap::new(),
            addresses: BTreeMap::new(),
            checks,
            out: Vec::new(),
            current: None,
            tail: None,
        }
    }

    fn print(mut self, nodes: &[Node], values: &[LoopValues]) -> String {
        self.label(nodes);
        let name = self.image.title(self.function).unwrap_or_else(|| "function".to_owned());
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
                Task::Else(depth, share) => {
                    if let Some(one) = open.last_mut() {
                        one.other = Some(self.out.len());
                        self.out.push(indented(depth, &with_share(share.as_deref(), "else")));
                    }
                }
                Task::EndIf { depth, negated, silent } => {
                    if let Some(one) = open.pop() {
                        self.close(&one, depth, &negated, silent);
                    }
                }
                Task::Node(node, depth) => match node {
                    Node::Block(block) => self.block(*block, depth),
                    Node::Loop { index, .. } if let Some(left) = self.left_out([node]) => {
                        let line =
                            with_share(self.loop_share(*index).as_deref(), &format!("loop L{}: {left}", index + 1));
                        self.out.push(indented(depth, &line));
                    }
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
                        } else if let Some(left) = self.left_out(taken.iter().chain(other)) {
                            let share = self.share_of(taken.iter().chain(other));
                            let when = if self.blocks_of(taken).is_empty() { no } else { yes };
                            self.push_shared(depth, &format!("if {when}: {left}"), offset, share.as_deref());
                        } else {
                            let shares = [self.share_of(taken), self.share_of(other)];
                            let head = self.out.len();
                            self.push_shared(depth, &format!("if {yes}"), offset, shares[0].as_deref());
                            let silent = [self.silent_insns(taken), self.silent_insns(other)];
                            tasks.push(Task::EndIf { depth, negated: no, silent });
                            self.arm(other, depth + 1, &mut tasks);
                            tasks.push(Task::Else(depth, shares[1].clone()));
                            self.arm(taken, depth + 1, &mut tasks);
                            open.push(OpenIf { head, other: None, shares });
                        }
                    }
                    Node::Check { block } => self.check(*block, depth),
                    Node::Switch { block, arms } => {
                        let offset = self.last(*block).map(|insn| insn.address);
                        self.push_at(depth, &format!("switch, {}", count(arms.len(), "arm")), offset);
                        for (number, arm) in arms.iter().enumerate().rev() {
                            self.arm(arm, depth + 2, &mut tasks);
                            let line = with_share(self.share_of(arm).as_deref(), &format!("arm {}", number + 1));
                            tasks.push(Task::Line(indented(depth + 1, &line)));
                        }
                    }
                    Node::Leave => self.out.push(indented(depth, "leave")),
                    Node::Again => self.out.push(indented(depth, "next turn")),
                    Node::Goto(block) => {
                        let line = format!("goto {}", self.label_of(*block));
                        self.out.push(indented(depth, &line));
                    }
                    Node::Return => {
                        if self.tail != Some((self.out.len(), depth)) {
                            self.out.push(indented(depth, "return"));
                        }
                    }
                },
            }
        }
        let notes = self.other_notes();
        let mut out = std::mem::take(&mut self.out);
        self.name_slots(&mut out);
        if self.detail == Detail::Outline {
            out = folded(out);
        }
        out.splice(1..1, notes);
        joined(&out)
    }

    fn arm<'n>(&self, nodes: &'n [Node], depth: usize, tasks: &mut Vec<Task<'n>>) {
        match self.left_out(nodes) {
            Some(left) => tasks.push(Task::Line(indented(depth, &left))),
            None => tasks.extend(nodes.iter().rev().map(|node| Task::Node(node, depth))),
        }
    }

    /// What is said in place of nodes that take little time. `None`: they are shown.
    fn left_out<'n>(&self, nodes: impl IntoIterator<Item = &'n Node>) -> Option<String> {
        let (profile, below) = (self.profile?, self.cold_below?);
        let blocks = self.blocks_of(nodes);
        let samples = profile.samples_of_blocks(&self.body.cfg, blocks.iter().copied())?;
        let size: usize = blocks.iter().map(|&block| self.body.cfg.insns_of(block).len()).sum();
        if samples >= below || size == 0 {
            return None;
        }
        // A `goto` that is shown can go there.
        let labels: Vec<&str> = blocks.iter().filter_map(|block| self.labels.get(block)).map(String::as_str).collect();
        let with = if labels.is_empty() { String::new() } else { format!(" with {}", labels.join(", ")) };
        Some(format!("{}{with} left out", count(size, "instruction")))
    }

    /// Takes away what an `if` does not need: an empty arm, or all of it.
    fn close(&mut self, one: &OpenIf, depth: usize, negated: &str, silent: [usize; 2]) {
        let Some(other) = one.other else { return };
        let then_empty = other == one.head + 1;
        let else_empty = self.out.len() == other + 1;
        // The line then says what the other arm does.
        let turned = format!("if {negated}");
        let turned = with_share(one.shares[1].as_deref(), &turned);
        if else_empty && then_empty && self.detail == Detail::Outline && silent != [0, 0] {
            self.out.truncate(other);
            if let Some(head) = self.out.get_mut(one.head) {
                *head = match silent {
                    [0, other] => indented(depth, &format!("{turned}: {}", count(other, "instruction"))),
                    [taken, 0] => format!("{head}: {}", count(taken, "instruction")),
                    [taken, other] => format!("{head}: {}, else {other}", count(taken, "instruction")),
                };
            }
        } else if else_empty {
            self.out.truncate(if then_empty { one.head } else { other });
        } else if then_empty {
            let offset = self.out.get(one.head).and_then(|line| line.rsplit_once(" @")).map(|(_, hex)| hex.to_owned());
            let mut head = indented(depth, &turned);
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
        isa::text(self.image, self.function, insn, &self.addresses)
    }

    /// The text with the name of the memory operand in it.
    fn said(&self, insn: &Insn) -> String {
        self.named(self.text(insn), insn)
    }

    fn named(&self, text: String, insn: &Insn) -> String {
        match self.fields.get(&insn.address) {
            // The name that the user gave a slot is put there instead.
            Some(name) if !self.slots().any(|(slot, label)| label.name.is_some() && text.contains(slot)) => {
                beside(text, name)
            }
            _ => text,
        }
    }

    fn with_offset(&self, line: String, address: u64) -> String {
        let note = self.note(address).map(|note| format!("  ; {note}")).unwrap_or_default();
        format!("{line:<OFFSET_COLUMN$} @{:x}{note}", address.wrapping_sub(self.function.address))
    }

    /// What the user said about a place inside the function.
    fn note(&self, address: u64) -> Option<String> {
        (address != self.function.address).then(|| self.image.given.places.get(&address))?.map(Label::text)
    }

    /// The same for a line of the outline, which has no offset.
    fn noted(&self, mut line: String, address: Option<u64>) -> String {
        if self.detail == Detail::Outline
            && let Some(note) = address.and_then(|address| self.note(address))
        {
            line.push_str("  ; ");
            line.push_str(&note);
        }
        line
    }

    /// The slots of the stack frame that the user named or noted.
    fn slots(&self) -> impl Iterator<Item = (&'a str, &'a Label)> {
        let slots = self.image.given.slots.iter().filter(|((function, _), _)| *function == self.function.address);
        slots.map(|((_, slot), label)| (slot.as_str(), label))
    }

    /// Puts the names of the slots beside their operands.
    fn name_slots(&self, lines: &mut [String]) {
        for (slot, name) in self.slots().filter_map(|(slot, label)| Some((slot, label.name.as_ref()?))) {
            let named = format!("{}={name}]", slot.trim_end_matches(']'));
            for line in lines.iter_mut().filter(|line| line.contains(slot)) {
                let longer = line.matches(slot).count() * (named.len() - slot.len());
                *line = line.replace(slot, &named);
                // The offsets stay in their column.
                for _ in 0..longer {
                    let Some(at) = line.rfind("   @") else { break };
                    line.remove(at);
                }
            }
        }
    }

    /// What the user said that no line says yet.
    fn other_notes(&self) -> Vec<String> {
        let (start, size) = (self.function.address, self.function.size);
        let places = self.image.given.places.iter().filter(|(at, _)| **at > start && **at - start < size);
        let places = places.map(|(at, label)| (format!("@{:x}", at - start), label.text()));
        let places = places.filter(|(_, text)| {
            let end = format!("; {text}");
            !self.out.iter().any(|line| line.ends_with(&end))
        });
        let slots = self.slots().filter(|(_, label)| label.note.is_some());
        let slots = slots.map(|(slot, label)| (slot.to_owned(), label.text()));
        places.chain(slots).map(|(place, text)| indented(1, &format!("{place}  {text}"))).collect()
    }

    /// A line of the structure, with the offset of its instruction in full detail.
    fn push_at(&mut self, depth: usize, text: &str, address: Option<u64>) {
        let share = address.and_then(|address| self.insn_share(address));
        self.push_shared(depth, text, address, share.as_deref());
    }

    /// The same with the share of what is under the line.
    fn push_shared(&mut self, depth: usize, text: &str, address: Option<u64>, share: Option<&str>) {
        let line = indented(depth, &with_share(share, text));
        let line = match address {
            Some(address) if self.detail == Detail::Full => self.with_offset(line, address),
            _ => line,
        };
        self.out.push(line);
    }

    /// The share of the samples on the instruction at `address`, in full detail. `None` where there are none.
    fn insn_share(&self, address: u64) -> Option<String> {
        let profile = self.profile.filter(|_| self.detail == Detail::Full)?;
        let at = self.body.cfg.insns.binary_search_by_key(&address, |insn| insn.address).ok()?;
        let insn = self.body.cfg.insns.get(at)?;
        profile.share(address, address.saturating_add(u64::from(insn.len)))
    }

    /// The blocks of some nodes and of those under them.
    fn blocks_of<'n>(&self, nodes: impl IntoIterator<Item = &'n Node>) -> BTreeSet<usize> {
        let mut blocks = BTreeSet::new();
        let mut left: Vec<&Node> = nodes.into_iter().collect();
        while let Some(node) = left.pop() {
            match node {
                Node::Block(block) | Node::Check { block } => {
                    blocks.insert(*block);
                }
                Node::Loop { index, .. } => {
                    blocks.extend(self.body.loops.get(*index).iter().flat_map(|one| &one.blocks))
                }
                Node::If { block, taken, other } => {
                    blocks.insert(*block);
                    left.extend(taken.iter().chain(other));
                }
                Node::Switch { block, arms } => {
                    blocks.insert(*block);
                    left.extend(arms.iter().flatten());
                }
                Node::Goto(_) | Node::Leave | Node::Again | Node::Return => {}
            }
        }
        blocks
    }

    fn share_of<'n>(&self, nodes: impl IntoIterator<Item = &'n Node>) -> Option<String> {
        self.profile?.share_of_blocks(&self.body.cfg, self.blocks_of(nodes))
    }

    /// The share of the samples in the loop at `index`, the loops in it included.
    fn loop_share(&self, index: usize) -> Option<String> {
        let profile = self.profile?;
        profile.share_of_blocks(&self.body.cfg, self.body.loops.get(index)?.blocks.iter().copied())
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
        let full = self.detail == Detail::Full;
        let insns = body.cfg.insns_of(block);
        // The instructions that get a line, in full detail with its text.
        let shown: Vec<(&Insn, Option<String>)> = if full {
            let lines = isa::lines(self.image, self.function, insns, &self.addresses).into_iter();
            let of = |address: u64| insns.binary_search_by_key(&address, |insn| insn.address).ok();
            let mut next = 0;
            let mut line = |(address, line): (u64, String)| {
                let at = of(address)?;
                let insn = insns.get(at)?;
                let folded = insns.get(std::mem::replace(&mut next, at + 1)..=at).unwrap_or_default();
                Some((insn, Some(self.with_fields(line, insn, folded))))
            };
            lines.filter_map(&mut line).collect()
        } else {
            insns.iter().map(|insn| (insn, None)).collect()
        };
        for (insn, said) in shown {
            match insn.flow {
                Flow::Jump(_) | Flow::Branch(_) | Flow::Return => continue,
                Flow::Next | Flow::Switch(_) | Flow::Stop if !full => continue,
                _ => {}
            }
            if full {
                // WHY: all of a shader is in one file and inlined into its entry, whose line says nothing.
                let here = match self.image.arch {
                    Arch::Dxil | Arch::SpirV => innermost_user(self.lines, insn.address).map(|frame| located(&frame)),
                    _ => source(self.lines, insn.address),
                };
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
                _ => said.unwrap_or_else(|| self.text(insn)),
            };
            let line = self.noted(line, Some(insn.address));
            self.push_at(depth, &line, Some(insn.address));
            if matches!(insn.flow, Flow::TailCall(_)) {
                self.tail = Some((self.out.len(), depth));
            }
        }
    }

    /// The line of an instruction with the fields that it uses. In WebAssembly it is the line of those `folded` into it too.
    fn with_fields(&self, line: String, insn: &Insn, folded: &[Insn]) -> String {
        if self.image.arch != Arch::Wasm {
            return self.named(line, insn);
        }
        let mut names: Vec<&str> = Vec::new();
        for name in folded.iter().filter_map(|insn| self.fields.get(&insn.address)) {
            if !names.contains(&name.as_str()) {
                names.push(name);
            }
        }
        if names.is_empty() { line } else { format!("{line}  ; {}", names.join(", ")) }
    }

    fn callee(&self, target: Option<u64>) -> String {
        match target {
            Some(address) => self.image.label(address).unwrap_or_else(|| "a function without a name".to_owned()),
            None => "through a register or memory".to_owned(),
        }
    }

    fn check(&mut self, block: usize, depth: usize) {
        let Some(branch) = self.last(block) else { return };
        let found = self.checks.get(&branch.address).copied();
        let kind = found.map_or("panic", |check| check_word(check.kind));
        let name = found.and_then(|check| check.name.as_deref()).map(names::display);
        let what = name.map_or_else(|| kind.to_owned(), |name| format!("{kind}, {name}"));
        let (yes, no) = self.condition(block);
        let cfg = &self.body.cfg;
        let jumps_to_panic = cfg.blocks.get(block).is_some_and(|here| {
            here.next.iter().any(|&next| {
                cfg.blocks.get(next).is_some_and(|b| b.never_returns)
                    && cfg.insns_of(next).first().is_some_and(|i| branch.flow == Flow::Branch(i.address))
            })
        });
        let line = format!("check if {}: {what}", if jumps_to_panic { yes } else { no });
        self.push_at(depth, &line, Some(branch.address));
    }

    /// When the branch at the end of the block jumps, and when it does not.
    fn condition(&self, block: usize) -> (String, String) {
        let cfg = &self.body.cfg;
        let Some(jump) = self.last(block) else { return Default::default() };
        let setter = self.flags_before(block, cfg.blocks.get(block).map_or(0, |b| b.end.saturating_sub(1)));
        let insn = setter.and_then(|at| cfg.insns.get(at));
        let (mut yes, mut no) = isa::condition(self.image, self.function, jump, insn, &self.addresses);
        if let Some(insn) = insn.filter(|_| self.image.arch.is_native()) {
            (yes, no) = (self.named(yes, insn), self.named(no, insn));
        }
        let origin = setter.filter(|_| self.detail == Detail::Outline).and_then(|at| self.origin(at, &yes));
        match origin {
            Some(origin) => (format!("{yes}{origin}"), format!("{no}{origin}")),
            None => (yes, no),
        }
    }

    /// Where a register in the condition got its value, when the condition alone says little about it: a load or an
    /// extract from a vector, in the block of the instruction `at` that sets the flags.
    fn origin(&self, at: usize, condition: &str) -> Option<String> {
        let cfg = &self.body.cfg;
        let setter = cfg.insns.get(at)?;
        let block = cfg.blocks.get(self.block_of(at)?)?;
        let in_address = |reg: Reg| setter.facts.mem.is_some_and(|mem| mem.base == Some(reg) || mem.index == Some(reg));
        condition.split(|c: char| !c.is_ascii_alphanumeric()).filter(|word| !word.is_empty()).find_map(|word| {
            let reg = (0..64)
                .map(Reg)
                .filter(|&reg| reg != Reg::SP && setter.facts.reads.has(reg) && !in_address(reg))
                .find(|&reg| is_part_of(word, &isa::register(self.image.arch, Holder::General(reg), 0)))?;
            let writer = cfg.insns.get(block.first..at)?.iter().rev().find(|insn| insn.facts.writes.has(reg))?;
            let loads = writer.facts.mem.is_some_and(|mem| mem.read);
            let extracts = writer.facts.vectors_read.0 != 0;
            (writer.flow == Flow::Next && (loads || extracts))
                .then(|| format!(" ({word} from `{}`)", self.said(writer)))
        })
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
                if isa::sets_flags(self.image, self.function, insn) {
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
        let inner = address.and_then(|address| innermost_user(self.lines, address));
        let place = match (&from, inner) {
            (Some(from), Some(inner)) if file_line(&inner) != *from => {
                format!("{}, inlined at {from}", located(&inner))
            }
            (from, _) => from.clone().unwrap_or_default(),
        };
        for part in [shape, format!("L{}", index + 1), place] {
            if !part.is_empty() {
                line.push_str("  ");
                line.push_str(&part);
            }
        }
        self.current = from;
        let line = self.noted(line, address);
        let share = self.loop_share(index);
        self.push_shared(depth, &line, address, share.as_deref());
        if let Some(values) = values {
            let groups = grouped(values.carried.iter().map(|one| self.carried(one, index)).collect());
            if groups.len() > 2 {
                self.out.push(indented(depth + 1, "carried:"));
                self.out.extend(groups.iter().map(|group| indented(depth + 2, group)));
            } else if !groups.is_empty() {
                self.out.push(indented(depth + 1, &format!("carried: {}", groups.join("; "))));
            }
        }
        if self.detail == Detail::Outline
            && let Some(memory) = self.memory(index)
        {
            self.out.push(indented(depth + 1, &memory));
        }
    }

    /// What the loop's own instructions load and store, the stack left out.
    fn memory(&self, index: usize) -> Option<String> {
        let one = self.body.loops.get(index)?;
        let inner: Vec<&[usize]> = (self.body.loops.iter())
            .filter(|other| other.parent == Some(index))
            .map(|other| other.blocks.as_slice())
            .collect();
        let shape = self.body.shapes.get(index);
        let spills: BTreeSet<u64> =
            shape.into_iter().flat_map(|s| s.spill_loads.iter().chain(&s.spill_stores)).copied().collect();
        let (mut loads, mut stores) = (Operands::default(), Operands::default());
        for &block in &one.blocks {
            if inner.iter().any(|blocks| blocks.contains(&block)) {
                continue;
            }
            for insn in self.body.cfg.insns_of(block) {
                let Some(mem) = insn.facts.mem else { continue };
                if mem.base == Some(Reg::SP) || spills.contains(&insn.address) {
                    continue;
                }
                let (place, disp) = self.operand(mem);
                let place = format!("{} [{place}", count(mem.size.into(), "byte"));
                let field = self.fields.get(&insn.address).map(String::as_str);
                if mem.read {
                    loads.add(&place, disp, field);
                }
                if mem.write {
                    stores.add(&place, disp, field);
                }
            }
        }
        let parts: Vec<String> = [("loads", loads), ("stores", stores)]
            .into_iter()
            .filter(|(_, operands)| !operands.list.is_empty())
            .map(|(word, operands)| format!("{word} {}", operands.text()))
            .collect();
        // Fields and elements of bytecode have no addresses and no sizes to tell.
        (!parts.is_empty() && !self.image.arch.is_bytecode()).then(|| format!("memory: {}", parts.join("; ")))
    }

    /// The address of a memory operand, and the displacement apart where registers are added to it.
    fn operand(&self, mem: Mem) -> (String, Option<i64>) {
        let name = |reg| isa::register(self.image.arch, Holder::General(reg), 0);
        let mut parts: Vec<String> = mem.base.map(name).into_iter().collect();
        if let Some(index) = mem.index {
            let scale = if mem.scale > 1 { format!("*{}", mem.scale) } else { String::new() };
            parts.push(format!("{}{scale}", name(index)));
        }
        // Without a base, a large displacement that something is at is an address, as in the text of an instruction.
        if mem.base.is_none() && mem.disp >= 0x1000 {
            let address = mem.disp.cast_unsigned();
            let at = (self.image.label(address)).or_else(|| self.image.read(address, 1).map(|_| "data".to_owned()));
            if let Some(at) = at {
                parts.push(at);
                return (parts.join("+"), None);
            }
        }
        if parts.is_empty() {
            return (hex(mem.disp), None);
        }
        (parts.join("+"), Some(mem.disp))
    }

    /// The name of a carried register and what is said of it.
    fn carried(&self, carried: &Carried, index: usize) -> (String, String) {
        let start = self.start(carried.holder, index).map(|value| format!(" from {value}")).unwrap_or_default();
        match &carried.turn {
            Turn::Step(by) => (isa::register(self.image.arch, carried.holder, 0), format!(" {by:+}{start}")),
            Turn::Chain(chain) => {
                let insns: Vec<&Insn> = chain.iter().filter_map(|&at| self.body.cfg.insns.get(at)).collect();
                let packed = insns.iter().map(|insn| insn.facts.packed).max().unwrap_or(0);
                let mut kinds: Vec<String> = Vec::new();
                for insn in insns {
                    let text = self.text(insn);
                    let kind = isa::mnemonic(self.image.arch, &text);
                    if !kind.is_empty() && kinds.len() < 4 && !kinds.iter().any(|k| k == kind) {
                        kinds.push(kind.to_owned());
                    }
                }
                let how = if chain.len() > 1 { " in a chain" } else { "" };
                let kinds = if kinds.is_empty() { String::new() } else { format!(" ({})", kinds.join(", ")) };
                let name = isa::register(self.image.arch, carried.holder, packed);
                let words = if chain.is_empty() {
                    format!("{start}: replaced each turn")
                } else {
                    format!("{start}: {}{how}{kinds}", count(chain.len(), "instruction"))
                };
                (name, words)
            }
        }
    }

    /// The constant that the holder has when the loop starts, whichever way leads there.
    fn start(&self, holder: Holder, index: usize) -> Option<String> {
        let cfg = &self.body.cfg;
        let one = self.body.loops.get(index)?;
        let first = cfg.blocks.get(one.header)?.first;
        let within = |at: usize| self.block_of(at).is_some_and(|block| one.blocks.binary_search(&block).is_ok());
        let mut values = values::origins(cfg, first, holder)
            .into_iter()
            .filter(|origin| !origin.is_some_and(within))
            .map(|origin| self.constant(cfg.insns.get(origin?)?));
        let value = values.next()??;
        values.all(|other| other.as_ref() == Some(&value)).then_some(value)
    }

    /// What the instruction sets a register to, when it reads nothing for it.
    fn constant(&self, insn: &Insn) -> Option<String> {
        let facts = &insn.facts;
        let reads =
            facts.reads.0 != 0 || facts.vectors_read.0 != 0 || facts.mem.is_some() || facts.frame_address.is_some();
        if reads || insn.flow != Flow::Next {
            return None;
        }
        let text = self.text(insn);
        let name = isa::mnemonic(self.image.arch, &text);
        if name.contains("xor") {
            return Some("0".to_owned());
        }
        let value = text.rsplit(", ").next()?.trim_start_matches('#');
        (name == "mov" && value.starts_with(|c: char| c == '-' || c.is_ascii_digit())).then(|| value.to_owned())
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
        for reg in (0..64).map(Reg).filter(|&reg| reg != Reg::SP && insn.facts.reads.has(reg)) {
            let holder = Holder::General(reg);
            read.push((isa::register(self.image.arch, holder, 0), values::origins(cfg, at, holder)));
        }
        for number in (0..32).filter(|&number| insn.facts.vectors_read.has(number)) {
            let holder = Holder::Vector(number);
            read.push((isa::register(self.image.arch, holder, insn.facts.packed), values::origins(cfg, at, holder)));
        }
        for (name, origins) in read {
            for origin in origins {
                let found = origin.and_then(|from| cfg.insns.get(from).map(|writer| (from, writer)));
                let Some((from, writer)) = found else {
                    out.push(indented(level, &format!("{name}: from the start of the function")));
                    continue;
                };
                let value = indented(level, &format!("{name}: {}", self.said(writer)));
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

/// Registers of which the same is said, named together, in the order of the first of each.
fn grouped(carried: Vec<(String, String)>) -> Vec<String> {
    let mut groups: Vec<(String, Vec<String>)> = Vec::new();
    let mut places: BTreeMap<String, usize> = BTreeMap::new();
    for (name, words) in carried {
        let place = *places.entry(words.clone()).or_insert(groups.len());
        match groups.get_mut(place) {
            Some((_, names)) => names.push(name),
            None => groups.push((words, vec![name])),
        }
    }
    groups.into_iter().map(|(words, names)| format!("{}{words}", names.join(", "))).collect()
}

/// A place, the range of its displacements, and the fields that it is.
type Operand<'f> = (String, Option<(i64, i64)>, Vec<Option<&'f str>>);

/// Memory operands, each place once with the range of its displacements.
#[derive(Default)]
struct Operands<'f> {
    list: Vec<Operand<'f>>,
    places: BTreeMap<String, usize>,
}

impl<'f> Operands<'f> {
    fn add(&mut self, place: &str, disp: Option<i64>, field: Option<&'f str>) {
        let at = *self.places.entry(place.to_owned()).or_insert(self.list.len());
        match self.list.get_mut(at) {
            Some((_, range, fields)) => {
                if !fields.contains(&field) {
                    fields.push(field);
                }
                if let (Some((low, high)), Some(disp)) = (range, disp) {
                    *low = (*low).min(disp);
                    *high = (*high).max(disp);
                }
            }
            None => self.list.push((place.to_owned(), disp.map(|disp| (disp, disp)), vec![field])),
        }
    }

    fn text(&self) -> String {
        let one = |(place, range, fields): &Operand<'_>| {
            let disp = match *range {
                None | Some((0, 0)) => String::new(),
                Some((low, high)) => {
                    let sign = if low < 0 { "" } else { "+" };
                    let end = if high == low { String::new() } else { format!("..{}", hex(high)) };
                    format!("{sign}{}{end}", hex(low))
                }
            };
            // As long as all are known, and few enough to read.
            let fields = fields.iter().copied().collect::<Option<Vec<_>>>().filter(|fields| fields.len() <= FIELDS);
            let fields = fields.map(|fields| format!("={}", fields.join(", "))).unwrap_or_default();
            format!("{place}{disp}{fields}]")
        };
        let mut text = self.list.iter().take(OPERANDS).map(one).collect::<Vec<_>>().join(", ");
        let more = self.list.len().saturating_sub(OPERANDS);
        if more > 0 {
            text.push_str(&format!(" and {more} more"));
        }
        text
    }
}

fn hex(value: i64) -> String {
    let sign = if value < 0 { "-" } else { "" };
    format!("{sign}0x{:x}", value.unsigned_abs())
}

/// Whether `word` names the register `full` or a part of it: `r10b` of `r10`, `al` of `rax`, `w3` of `x3`.
fn is_part_of(word: &str, full: &str) -> bool {
    if word == full {
        return true;
    }
    match full.as_bytes() {
        [b'r', digits @ ..] if digits.iter().all(u8::is_ascii_digit) => {
            matches!(word.strip_prefix(full), Some("d" | "w" | "b"))
        }
        [b'r', _, b'x'] => full.get(1..).zip(full.get(1..2)).is_some_and(|(short, letter)| {
            word.strip_prefix('e') == Some(short)
                || word == short
                || matches!(word.strip_prefix(letter), Some("l" | "h"))
        }),
        [b'r', _, _] => full.get(1..).is_some_and(|short| {
            word.strip_prefix('e') == Some(short) || word == short || word.strip_prefix(short) == Some("l")
        }),
        [b'x', ..] => word.strip_prefix('w') == full.get(1..),
        _ => false,
    }
}

/// A line without where the register of its condition came from.
fn without_origin(line: &str) -> String {
    if let Some((head, tail)) = line.split_once(" from `")
        && let Some((head, _)) = head.rsplit_once(" (")
        && let Some((_, after)) = tail.split_once("`)")
    {
        return format!("{head}{after}");
    }
    line.to_owned()
}

fn depth_of(line: &str) -> usize {
    line.len() - line.trim_start().len()
}

/// The number of lines of the line `at` with what is under it and its `else`. `None`: more than may be folded.
fn piece(lines: &[String], at: usize) -> Option<usize> {
    let depth = depth_of(lines.get(at)?);
    let under = |line: &&String| depth_of(line) > depth || (depth_of(line) == depth && line.trim_start() == "else");
    let length = 1 + lines.iter().skip(at + 1).take(REPEATED_LINES).take_while(under).count();
    (length <= REPEATED_LINES).then_some(length)
}

/// Single lines are only worth saying once for checks and calls. Labels and jumps to them stay where they are.
fn may_fold(piece: &[String]) -> bool {
    match piece {
        [line] => line.trim_start().starts_with("check ") || line.trim_start().starts_with("call: "),
        _ => !piece.iter().any(|line| {
            let line = line.trim_start();
            let number = line.strip_prefix('b').and_then(|rest| rest.strip_suffix(':'));
            number.is_some_and(|number| number.bytes().all(|b| b.is_ascii_digit())) || line.contains("goto ")
        }),
    }
}

/// Says once what repeats one right after the other.
fn folded(lines: Vec<String>) -> Vec<String> {
    let keys: Vec<String> = lines.iter().map(|line| without_origin(line)).collect();
    let mut out = Vec::new();
    let mut at = 0;
    while let Some(line) = lines.get(at) {
        let whole = piece(&keys, at);
        let length = whole.unwrap_or(1);
        let first = keys.get(at..at + length).filter(|first| whole.is_some() && may_fold(first));
        let mut times = 1;
        if let Some(first) = first {
            while piece(&keys, at + times * length) == Some(length)
                && keys.get(at + times * length..at + (times + 1) * length) == Some(first)
            {
                times += 1;
            }
        }
        if times > 1 {
            out.push(format!("{line}  ({times} times)"));
            out.extend(lines.iter().skip(at + 1).take(length - 1).cloned());
            at += times * length;
        } else {
            out.push(line.clone());
            at += 1;
        }
    }
    out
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

/// The text after its share, where it has one.
fn with_share(share: Option<&str>, text: &str) -> String {
    match share {
        Some(share) => format!("{}  {text}", share.trim_start()),
        None => text.to_owned(),
    }
}

/// `file:line` of the outermost frame that is not in a library.
fn source(lines: &Lines, address: u64) -> Option<String> {
    let frames = named_frames(lines, address);
    let (outer, _) = frames.iter().rev().find(|(_, users)| *users).or_else(|| frames.last())?;
    Some(file_line(outer))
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

#[cfg(test)]
mod tests {
    use iced_x86::code_asm::{
        CodeAssembler, dword_ptr, qword_ptr, r8, r10, r10b, r10d, rax, rbx, rcx, rdi, rdx, rsi, rsp,
    };

    use super::*;
    use crate::model::{Frame, Loop, Ranges, Segment};

    #[test]
    fn repeated_checks_are_said_once() {
        let lines = ["  check if a: bounds", "  check if a: bounds", "  leave", "  leave"].map(str::to_owned).to_vec();
        assert_eq!(folded(lines), ["  check if a: bounds  (2 times)", "  leave", "  leave"]);
    }

    fn owned(lines: &[&str]) -> Vec<String> {
        lines.iter().map(|&line| line.to_owned()).collect()
    }

    #[test]
    fn repeated_blocks_are_said_once() {
        let lines = owned(&[
            "  if a != 0 (a from `x`)",
            "    1 store",
            "  if a != 0 (a from `y`)",
            "    1 store",
            "  if a != 0",
            "    1 store",
            "  leave",
        ]);
        assert_eq!(folded(lines), ["  if a != 0 (a from `x`)  (3 times)", "    1 store", "  leave"]);
        let with_else = owned(&["  if a", "    x", "  else", "    y", "  if a", "    x", "  else", "    y"]);
        assert_eq!(folded(with_else), ["  if a  (2 times)", "    x", "  else", "    y"]);
    }

    #[test]
    fn only_complete_blocks_without_labels_are_folded() {
        for lines in [
            owned(&["  if a", "    1 store", "  if a", "    1 store", "    call: f"]),
            owned(&["  if a", "    goto b1", "  if a", "    goto b1"]),
            owned(&["  if a", "    b1:", "  if a", "    b1:"]),
            owned(&["  1 store", "  1 store"]),
            owned(&["  a", "   1", "   2", "   3", "   4", "   5", "   6"].repeat(2)),
        ] {
            assert_eq!(folded(lines.clone()), lines);
        }
    }

    #[test]
    fn registers_with_the_same_words_are_named_together() {
        let one = |name: &str, words: &str| (name.to_owned(), words.to_owned());
        let carried = vec![one("rax", " +32"), one("rcx", ": replaced each turn"), one("rdx", " +32")];
        assert_eq!(grouped(carried), ["rax, rdx +32", "rcx: replaced each turn"]);
    }

    #[test]
    fn a_loop_says_what_it_carries_and_touches() {
        let (image, function, body) = built(|a| {
            let mut top = a.create_label();
            a.set_label(&mut top).unwrap();
            a.mov(rax, qword_ptr(rdi + rcx * 4)).unwrap();
            a.mov(rdx, qword_ptr(rdi + rcx * 4 + 0x20)).unwrap();
            a.mov(qword_ptr(rsi + rcx * 4), rax).unwrap();
            a.mov(qword_ptr(rsp + 8), rdx).unwrap();
            a.imul_2(rbx, rbx).unwrap();
            a.add(rsi, 8).unwrap();
            a.add(rcx, 1).unwrap();
            a.cmp(rcx, r8).unwrap();
            a.jb(top).unwrap();
            a.ret().unwrap();
        });
        let text = show(&image, &function, &body, &Lines::default(), &Fields::new(), Detail::Outline);
        let carried = "    carried:\n      rcx +1\n      rbx: 1 instruction (imul)\n      rsi +8\n";
        assert!(text.contains(carried), "{text}");
        let memory = "    memory: loads 8 bytes [rdi+rcx*4+0x0..0x20]; stores 8 bytes [rsi+rcx*4]\n";
        assert!(text.contains(memory), "{text}");
        let full = show(&image, &function, &body, &Lines::default(), &Fields::new(), Detail::Full);
        assert!(!full.contains("memory:"), "{full}");
    }

    #[test]
    fn fields_stand_in_the_operands() {
        let (image, function, body) = built(|a| {
            let mut top = a.create_label();
            a.set_label(&mut top).unwrap();
            a.mov(rax, qword_ptr(rdi + 8)).unwrap();
            a.mov(rdi, qword_ptr(rdi)).unwrap();
            a.test(rax, rax).unwrap();
            a.jne(top).unwrap();
            a.ret().unwrap();
        });
        let at = function.address;
        let fields: Fields = [(at, "n.id".to_owned()), (at + 4, "n.next".to_owned())].into();
        let show = |detail| show(&image, &function, &body, &Lines::default(), &fields, detail);
        let full = show(Detail::Full);
        assert!(full.contains("mov rax, [rdi+8=n.id] ") && full.contains("mov rdi, [rdi=n.next] "), "{full}");
        let outline = show(Detail::Outline);
        assert!(outline.contains("memory: loads 8 bytes [rdi+0x0..0x8=n.id, n.next]\n"), "{outline}");
        let why = why(&image, &function, &body, &Lines::default(), &fields, at + 7).unwrap();
        assert!(why.contains("rax: mov rax, [rdi+8=n.id]"), "{why}");
    }

    #[test]
    fn many_operands_are_cut_short() {
        let mut operands = Operands::default();
        for place in ["a", "b", "c", "d", "e", "f", "g", "h"] {
            operands.add(place, Some(-8), None);
        }
        operands.add("a", Some(0x10), None);
        assert_eq!(operands.text(), "a-0x8..0x10], b-0x8], c-0x8], d-0x8], e-0x8], f-0x8] and 2 more");
    }

    #[test]
    fn a_value_that_starts_as_a_constant_says_so() {
        let (image, function, body) = built(|a| {
            let mut top = a.create_label();
            a.xor(rax, rax).unwrap();
            a.mov(r10d, 7).unwrap();
            a.set_label(&mut top).unwrap();
            a.imul_2(rax, r10).unwrap();
            a.add(r10, 1).unwrap();
            a.add(rcx, 4).unwrap();
            a.cmp(rcx, rdx).unwrap();
            a.jne(top).unwrap();
            a.ret().unwrap();
        });
        let text = show(&image, &function, &body, &Lines::default(), &Fields::new(), Detail::Outline);
        for line in ["rax from 0: 1 instruction (imul)", "rcx +4\n", "r10 +1 from 7\n"] {
            assert!(text.contains(line), "{text}");
        }
    }

    #[test]
    fn a_condition_on_a_loaded_register_says_where_it_is_from() {
        let (image, function, body) = built(|a| {
            let mut skip = a.create_label();
            a.mov(r10d, dword_ptr(rdi)).unwrap();
            a.test(r10b, 1).unwrap();
            a.je(skip).unwrap();
            a.mov(qword_ptr(rsi), rax).unwrap();
            a.set_label(&mut skip).unwrap();
            a.ret().unwrap();
        });
        let text = show(&image, &function, &body, &Lines::default(), &Fields::new(), Detail::Outline);
        assert!(text.contains("(r10b from `mov r10d, [rdi]`)"), "{text}");
        let full = show(&image, &function, &body, &Lines::default(), &Fields::new(), Detail::Full);
        assert!(!full.contains(" from `"), "{full}");
    }

    #[test]
    fn parts_of_registers() {
        for (word, full) in [("r10b", "r10"), ("al", "rax"), ("edx", "rdx"), ("sil", "rsi"), ("w3", "x3")] {
            assert!(is_part_of(word, full), "{word}");
        }
        for (word, full) in [("r1", "r10"), ("r10", "r1"), ("al", "rbx"), ("1", "rax"), ("x", "")] {
            assert!(!is_part_of(word, full), "{word}");
        }
    }

    #[test]
    fn no_return_after_a_tail_call() {
        let (image, function, body) = built(|a| {
            a.jmp(0x5000u64).unwrap();
        });
        let lines = Lines::default();
        let fields = Fields::new();
        let printer = Printer::new(&image, &function, &body, &lines, &fields, Detail::Outline);
        let nodes = [Node::Block(0), Node::Return];
        assert_eq!(printer.print(&nodes, &[]), "kernel  1 instruction\n  tail call: a function without a name\n");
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
            ranges: Ranges::of([(0x10, 0x20, vec![frame(0, 3), frame(1, 7), frame(0, 9)])]),
            files: vec!["/rustc/abc/library/core/src/iter.rs".to_owned(), "C:\\work\\sum.rs".to_owned()],
            functions: Vec::new(),
        };
        assert_eq!(source(&lines, 0x10), Some("sum.rs:7".to_owned()));
        assert_eq!(source(&lines, 0x20), None);
    }

    #[test]
    fn a_loop_names_its_innermost_line_of_the_user_where_it_differs() {
        let (image, func, body) = built(|a| {
            a.nop().unwrap();
            let mut top = a.create_label();
            a.set_label(&mut top).unwrap();
            a.add(rax, 1).unwrap();
            a.cmp(rax, rdi).unwrap();
            a.jne(top).unwrap();
            a.ret().unwrap();
        });
        let frame = |file, line, function| Frame { file: Some(file), line, function: Some(function) };
        let lines = |frames: Vec<Frame>| Lines {
            ranges: Ranges::of([(0x1001, 0x1008, frames)]),
            files: vec!["C:\\work\\kernel.rs".to_owned(), "C:\\work\\dispatch.rs".to_owned()],
            functions: vec!["inner".to_owned(), "dispatch".to_owned()],
        };
        let fields = Fields::new();
        let inlined = lines(vec![frame(0, 5, 0), frame(1, 20, 1)]);
        let text = show(&image, &func, &body, &inlined, &fields, Detail::Outline);
        assert!(text.contains("L1  kernel.rs:5 in inner, inlined at dispatch.rs:20"), "{text}");
        let direct = lines(vec![frame(0, 5, 0)]);
        let text = show(&image, &func, &body, &direct, &fields, Detail::Outline);
        assert!(!text.contains(" in inner"), "{text}");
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
        let fields = Fields::new();
        let printer = Printer::new(&image, &function, &body, &lines, &fields, Detail::Outline);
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
        assert_eq!(why(&image, &function, &body, &lines, &Fields::new(), 0x1001), None);
        assert_eq!(why(&image, &function, &body, &lines, &Fields::new(), 0), None);
        assert!(why(&image, &function, &body, &lines, &Fields::new(), 0x1000).is_some_and(|text| text.contains("@0")));
    }

    #[test]
    fn nothing_decoded_is_only_the_head() {
        let (image, function) = (Image::default(), Function { address: 0, size: 0, name: None });
        let text = show(&image, &function, &Body::default(), &Lines::default(), &Fields::new(), Detail::Full);
        assert_eq!(text, "function  0 instructions\n");
    }

    #[test]
    fn the_arms_of_a_branch_have_their_shares() {
        use crate::run::profile::Samples;
        use std::time::Duration;

        let (image, function, body) = built(|a| {
            let (mut other, mut end) = (a.create_label(), a.create_label());
            a.test(rdi, rdi).unwrap();
            a.je(other).unwrap();
            a.mov(qword_ptr(rsi), rax).unwrap();
            a.jmp(end).unwrap();
            a.set_label(&mut other).unwrap();
            a.mov(qword_ptr(rdx), rax).unwrap();
            a.set_label(&mut end).unwrap();
            a.ret().unwrap();
        });
        let [_, _, taken, _, other, ret] = body.cfg.insns.as_slice() else { panic!("other instructions") };
        let samples = Samples {
            at: [(taken.address, 7), (other.address, 2), (ret.address, 1)].into(),
            elsewhere: BTreeMap::new(),
        };
        let profile = Profile::new(&samples, image.base, Duration::from_secs(1), true);
        let (lines, fields) = (Lines::default(), Fields::new());
        let shown = with_profile(
            &image,
            &function,
            &body,
            &lines,
            &fields,
            Detail::Outline,
            Some(Time { profile: &profile, hot: false }),
        );
        assert!(shown.contains(" 20.0 %  if ") && shown.contains(" 70.0 %  else"), "{shown}");
        let full = with_profile(
            &image,
            &function,
            &body,
            &lines,
            &fields,
            Detail::Full,
            Some(Time { profile: &profile, hot: false }),
        );
        assert!(full.contains(" 20.0 %  if ") && full.contains(" 70.0 %  else"), "{full}");
        assert!(full.contains(" 70.0 %  mov ") && !full.contains(" 0.0 %"), "{full}");
        assert!(!show(&image, &function, &body, &lines, &fields, Detail::Outline).contains('%'));
    }

    #[test]
    fn hot_leaves_out_what_takes_little_time() {
        use crate::run::profile::Samples;
        use std::time::Duration;

        let (image, function, body) = built(|a| {
            let (mut other, mut end, mut top) = (a.create_label(), a.create_label(), a.create_label());
            a.test(rdi, rdi).unwrap();
            a.je(other).unwrap();
            a.set_label(&mut top).unwrap();
            a.mov(qword_ptr(rsi), rax).unwrap();
            a.dec(rdi).unwrap();
            a.jne(top).unwrap();
            a.jmp(end).unwrap();
            a.set_label(&mut other).unwrap();
            a.mov(qword_ptr(rdx), rax).unwrap();
            a.set_label(&mut end).unwrap();
            a.ret().unwrap();
        });
        let (lines, fields) = (Lines::default(), Fields::new());
        let [_, _, in_loop, _, _, _, other, _] = body.cfg.insns.as_slice() else { panic!("other instructions") };
        let hot = |in_loop_count, other_count| {
            let at = [(in_loop.address, in_loop_count), (other.address, other_count)].into();
            let samples = Samples { at, elsewhere: BTreeMap::new() };
            let profile = Profile::new(&samples, image.base, Duration::from_secs(1), true);
            let time = Some(Time { profile: &profile, hot: true });
            with_profile(&image, &function, &body, &lines, &fields, Detail::Outline, time)
        };
        let text = hot(98, 2);
        assert!(
            text.contains("98.0 %  loop main") && text.contains("2.0 %  if rdi == 0: 1 instruction left out"),
            "{text}"
        );
        let text = hot(2, 98);
        assert!(!text.contains("loop main") && text.contains("instructions left out"), "{text}");
        // With so few samples nothing is known to be cold.
        assert!(hot(9, 0).starts_with("Too few samples in this function to leave anything out.\nkernel"));
    }
}
