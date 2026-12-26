//! Joins findings with source lines and remarks.

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::rc::Rc;

use crate::model::{
    Body, Change, Evidence, Finding, Frame, FunctionDiff, Image, Lines, Reason, Remark, RemarkKind, Source,
};
use crate::names;

const SOURCES: usize = 4;
const REMARKS: usize = 3;

/// Fills `reasons` of each entry: one for each finding. `diffs` must be of the two images.
pub fn attach(diffs: &mut [FunctionDiff], old: (&Image, &Evidence), new: (&Image, &Evidence)) {
    if [old.1, new.1].iter().all(|e| e.lines.ranges.is_empty() && e.remarks.is_empty()) {
        return;
    }
    let old = Side::new(old);
    let new = Side::new(new);
    for diff in diffs {
        let loops = diff.findings.iter().any(|finding| of_whole_loops(&finding.change));
        let old = InFunction { side: &old, body: old.body(diff.pair.old, loops), name: diff.old_name.as_deref() };
        let new = InFunction { side: &new, body: new.body(diff.pair.new, loops), name: diff.new_name.as_deref() };
        diff.reasons = diff.findings.iter().map(|finding| reason(finding, &old, &new)).collect();
    }
}

/// Whether the finding is about loops as a whole, and names only where they start.
fn of_whole_loops(change: &Change) -> bool {
    matches!(change, Change::Vector | Change::Unrolled | Change::Loops)
}

/// One side of one pair of functions.
struct InFunction<'s, 'a> {
    side: &'s Side<'a>,
    /// Only where a finding and the remarks need it.
    body: Option<Body>,
    /// Raw.
    name: Option<&'s str>,
}

impl InFunction<'_, '_> {
    fn remarks(&self, change: &Change, callee: Option<&str>, missed: bool, at: &[u64]) -> Vec<Remark> {
        // A call that is not there has no address: what is left is that the compiler put its body in its place.
        if at.is_empty() {
            return self.side.inlined(callee, self.name);
        }
        match &self.body {
            Some(body) if of_whole_loops(change) => {
                self.side.remarks(change, callee, missed, self.name, &whole_loops(body, at))
            }
            _ => self.side.remarks(change, callee, missed, self.name, at),
        }
    }
}

/// The addresses, and those of every instruction of the loops that start at one of them.
fn whole_loops(body: &Body, starts: &[u64]) -> Vec<u64> {
    let mut all = starts.to_vec();
    for found in &body.loops {
        let start = body.cfg.insns_of(found.header).first();
        if start.is_some_and(|insn| starts.contains(&insn.address)) {
            all.extend(found.blocks.iter().flat_map(|&block| body.cfg.insns_of(block)).map(|insn| insn.address));
        }
    }
    all
}

fn reason(finding: &Finding, old: &InFunction, new: &InFunction) -> Reason {
    // For a width or a number of copies, less is the side the optimizer left alone. For all else, more is.
    let (old_missed, new_missed) = match finding.change {
        Change::Vector | Change::Unrolled => (finding.old < finding.new, finding.new < finding.old),
        _ => (finding.old > finding.new, finding.new > finding.old),
    };
    let callee = match &finding.change {
        Change::Call(Some(name)) => Some(names::key(name)),
        _ => None,
    };
    Reason {
        old_source: old.side.sources(&finding.old_at),
        new_source: new.side.sources(&finding.new_at),
        old_remarks: old.remarks(&finding.change, callee.as_deref(), old_missed, &finding.old_at),
        new_remarks: new.remarks(&finding.change, callee.as_deref(), new_missed, &finding.new_at),
    }
}

/// A path in one spelling, so that two can be compared.
pub(crate) fn normal(path: &str) -> String {
    path.to_lowercase().split(['/', '\\']).filter(|part| !part.is_empty() && *part != ".").fold(
        String::new(),
        |mut all, part| {
            all.push('/');
            all.push_str(part);
            all
        },
    )
}

fn parts(path: &str) -> impl Iterator<Item = &str> {
    path.rsplit('/').filter(|part| !part.is_empty())
}

fn file_name(path: &str) -> &str {
    parts(path).next().unwrap_or_default()
}

/// The common tail is the file name and, where both paths have one, the folder of it: `mod.rs` alone says little.
fn same_file(a: &str, b: &str) -> bool {
    let common = parts(a).zip(parts(b)).take_while(|(a, b)| a == b).count();
    common > 0 && common >= parts(a).take(2).count().min(parts(b).take(2).count())
}

/// Takes a normalized path.
pub(crate) fn is_users(path: &str) -> bool {
    const ELSEWHERE: [&str; 11] = [
        "/lib/rustlib/src/rust/",
        "/rust/deps/",
        "/registry/src/",
        "/cargo/git/checkouts/",
        "/.cargo/git/checkouts/",
        "/program files",
        "/windows kits/",
        "/vc/tools/msvc/",
        "/vctools/",
        "/minkernel/crts/",
        "/applications/xcode",
    ];
    let toolchain = path.starts_with("/rustc/") && path.contains("/library/");
    let system = ["/usr/include/", "/usr/lib/", "/usr/local/include/"].iter().any(|at| path.starts_with(at));
    !path.is_empty() && !toolchain && !system && !ELSEWHERE.iter().any(|part| path.contains(part))
}

/// The frames at `address` that name a line, innermost first, each with whether its file is the user's.
#[must_use]
pub(crate) fn named_frames(lines: &Lines, address: u64) -> Vec<(Source, bool)> {
    lines
        .at(address)
        .iter()
        .filter_map(|frame| {
            let file = lines.files.get(frame.file?)?;
            (frame.line > 0).then(|| {
                let function = frame.function.and_then(|f| lines.functions.get(f)).cloned();
                let source = Source { file: file.clone(), line: frame.line, function };
                (source, is_users(&normal(file)))
            })
        })
        .collect()
}

/// The frame that names the user's line: the innermost one in a file of the user's, else the outermost one.
#[must_use]
pub(crate) fn lead_frame(frames: &[(Source, bool)]) -> Option<usize> {
    frames.iter().position(|(_, users)| *users).or_else(|| frames.len().checked_sub(1))
}

/// The innermost line of the user's code at `address`, as diff names it.
#[must_use]
pub(crate) fn innermost_user(lines: &Lines, address: u64) -> Option<Source> {
    let frames = named_frames(lines, address);
    let at = lead_frame(&frames)?;
    frames.into_iter().nth(at).map(|(source, _)| source)
}

/// `file:line`, with the file by its name.
#[must_use]
pub(crate) fn file_line(source: &Source) -> String {
    let name = source.file.rsplit(['/', '\\']).next().unwrap_or_default();
    format!("{name}:{}", source.line)
}

/// `file:line`, and the function after ` in` where it is known.
#[must_use]
pub(crate) fn located(source: &Source) -> String {
    match &source.function {
        Some(function) => format!("{} in {}", file_line(source), names::display(function)),
        None => file_line(source),
    }
}

struct File {
    path: String,
    users: bool,
}

struct Known<'a> {
    remark: &'a Remark,
    /// Place in the list of remarks.
    order: usize,
    path: String,
    /// Keys of the names that an `inline` remark can be about: those before "into".
    callees: Vec<String>,
}

/// The evidence of one build, indexed.
struct Side<'a> {
    image: &'a Image,
    evidence: &'a Evidence,
    /// One for each of `Lines::files`.
    files: Vec<File>,
    /// By file name, then line.
    remarks: HashMap<String, HashMap<u32, Vec<Known<'a>>>>,
    /// What was inlined: by the key of the callee, the key of the caller and the remark that says so.
    inlined: HashMap<String, Vec<(Rc<str>, &'a Remark)>>,
}

/// The function that a call was inlined into.
fn caller(remark: &Remark) -> Option<&str> {
    remark.function.as_deref().or_else(|| {
        let (_, rest) = remark.message.split_once(" into ")?;
        match rest.strip_prefix('\'') {
            Some(quoted) => quoted.split_once('\'').map(|(name, _)| name),
            None => rest.split_whitespace().next(),
        }
    })
}

/// The message with the names of symbols as people write them.
fn readable(message: &str) -> String {
    let in_name = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '$' | '.' | '@');
    let mut text = String::with_capacity(message.len());
    for piece in message.split_inclusive(|c: char| !in_name(c)) {
        // A full stop at the end belongs to the sentence.
        let word = piece.trim_end_matches(|c: char| c == '.' || !in_name(c));
        if word.starts_with("_R") || word.starts_with("_Z") {
            text.push_str(&names::display(word));
        } else {
            text.push_str(word);
        }
        text.push_str(piece.strip_prefix(word).unwrap_or_default());
    }
    text
}

/// The first few that say different things, as they are shown.
fn best<'a>(remarks: impl Iterator<Item = &'a Remark>) -> Vec<Remark> {
    let mut best: Vec<Remark> = Vec::new();
    for remark in remarks {
        if best.len() >= REMARKS {
            break;
        }
        let message = readable(&remark.message);
        if !best.iter().any(|b| b.pass == remark.pass && b.kind == remark.kind && b.message == message) {
            best.push(Remark { message, ..remark.clone() });
        }
    }
    best
}

fn callees(message: &str) -> Vec<String> {
    let head = message.split_once(" into ").map_or(message, |(head, _)| head);
    let quote = |c: char| matches!(c, '\'' | '"' | '`');
    // A demangled C++ name has spaces in it, and is found between its quotes.
    let quoted = head.strip_prefix('\'').and_then(|rest| rest.split_once('\'')).map(|(name, _)| name);
    quoted
        .into_iter()
        .chain(head.split_whitespace().map(|word| word.trim_matches(quote)))
        .filter(|word| !word.is_empty())
        .map(names::key)
        .collect()
}

/// How telling a pass is for a change. `None`: the remark is about something else.
fn pass_rank(change: &Change, callee: Option<&str>, known: &Known) -> Option<u8> {
    let pass = known.remark.pass.as_str();
    // Counts of instructions, which name every pass in their text.
    if pass == "size-info" {
        return None;
    }
    let order: &[&str] = match change {
        Change::Vector => &["loop-vectorize", "slp-vectorizer", "loop-unroll"],
        Change::Unrolled => &["loop-unroll", "loop-vectorize", "slp-vectorizer"],
        Change::Loops => &["loop-vectorize", "loop-unroll", "loop-distribute"],
        Change::EarlyExit | Change::Branch | Change::Shuffle | Change::OverlapTest => &["loop-vectorize"],
        Change::Convert => &["loop-vectorize", "slp-vectorizer"],
        Change::Check(_) => &["loop-vectorize", "licm"],
        Change::FixedStore => &["licm"],
        Change::FixedLoad => &["licm", "gvn"],
        Change::Spill => &["regalloc"],
        Change::Call(_) => {
            let named = callee.is_some_and(|callee| known.callees.iter().any(|name| name == callee));
            return (pass == "inline" && named).then_some(0);
        }
        Change::Division | Change::FloatDivision => &[],
    };
    // These passes speak of much else on the same line: register copies, hoisted arithmetic, loads beside a store.
    let words: &[&str] = match (change, pass) {
        (Change::Spill, "regalloc") => &["spill", "reload"],
        (Change::Check(_), "licm") => &["icmp"],
        (Change::FixedStore, "licm") => &["store", "memory location"],
        (Change::FixedLoad, "licm" | "gvn") => &["load", "memory location"],
        _ => &[],
    };
    if !words.is_empty() && !words.iter().any(|word| known.remark.message.contains(word)) {
        return None;
    }
    let listed = order.iter().position(|&name| name == pass).and_then(|at| u8::try_from(at).ok());
    // Such as the target advising against unrolling a loop that has a call.
    listed.or_else(|| (*change == Change::Unrolled && known.remark.message.contains("unroll")).then_some(3))
}

fn kind_rank(kind: RemarkKind, missed: bool) -> u8 {
    match (kind, missed) {
        (RemarkKind::Analysis, true) | (RemarkKind::Passed, false) => 0,
        (RemarkKind::Missed, true) | (RemarkKind::Analysis, false) => 1,
        (RemarkKind::Passed, true) | (RemarkKind::Missed, false) => 2,
    }
}

impl<'a> Side<'a> {
    fn new((image, evidence): (&'a Image, &'a Evidence)) -> Self {
        let files = evidence
            .lines
            .files
            .iter()
            .map(|file| {
                let path = normal(file);
                File { users: is_users(&path), path }
            })
            .collect();
        let mut remarks: HashMap<String, HashMap<u32, Vec<Known>>> = HashMap::new();
        let mut seen = BTreeSet::new();
        for (order, remark) in evidence.remarks.iter().enumerate() {
            let path = normal(&remark.file);
            if remark.line == 0 || path.is_empty() {
                continue;
            }
            // A line of the standard library gets the same remark from every function it is inlined into.
            if !seen.insert((remark.pass.as_str(), remark.kind, remark.message.as_str(), remark.line, path.clone())) {
                continue;
            }
            let callees = if remark.pass == "inline" { callees(&remark.message) } else { Vec::new() };
            remarks.entry(file_name(&path).to_owned()).or_default().entry(remark.line).or_default().push(Known {
                remark,
                order,
                path,
                callees,
            });
        }
        let mut inlined: HashMap<String, Vec<(Rc<str>, &Remark)>> = HashMap::new();
        // Not from the index above: a remark without a place still says what was inlined.
        for remark in &evidence.remarks {
            if remark.pass != "inline" || remark.kind != RemarkKind::Passed {
                continue;
            }
            let Some(caller) = caller(remark).map(names::key) else { continue };
            let caller: Rc<str> = caller.into();
            for callee in callees(&remark.message) {
                inlined.entry(callee).or_default().push((Rc::clone(&caller), remark));
            }
        }
        Self { image, evidence, files, remarks, inlined }
    }

    /// `None` when not wanted, or when there are no remarks to look for in it.
    fn body(&self, function: Option<usize>, wanted: bool) -> Option<Body> {
        if !wanted || self.remarks.is_empty() {
            return None;
        }
        let function = self.image.functions.get(function?)?;
        Some(crate::diff::body(self.image, function))
    }

    /// The remarks that say that `callee`, a key, was inlined into `caller`, a raw name.
    fn inlined(&self, callee: Option<&str>, caller: Option<&str>) -> Vec<Remark> {
        let (Some(callee), Some(caller)) = (callee, caller) else { return Vec::new() };
        best(self.chain(callee, &names::key(caller)).into_iter())
    }

    /// The remarks that say how `callee` came to be in `into`, both keys: directly, or else over the functions that it
    /// was inlined into first, the shortest way. Of a long way the start and the end are kept.
    fn chain(&self, callee: &str, into: &str) -> Vec<&'a Remark> {
        let first = self.inlined.get(callee).into_iter().flatten();
        let direct: Vec<&Remark> = first.filter(|(to, _)| &**to == into).map(|&(_, remark)| remark).collect();
        if !direct.is_empty() {
            return direct;
        }
        // For each function reached: the one before it, and the remark that leads from there.
        let mut reached: HashMap<&str, (&str, &Remark)> = HashMap::new();
        let mut queue = VecDeque::from([callee]);
        while let Some(from) = queue.pop_front() {
            for &(ref to, remark) in self.inlined.get(from).into_iter().flatten() {
                let to: &str = to;
                if to == callee || reached.contains_key(to) {
                    continue;
                }
                reached.insert(to, (from, remark));
                queue.push_back(to);
            }
            if reached.contains_key(into) {
                break;
            }
        }
        let mut path = Vec::new();
        let mut at = into;
        while let Some(&(before, remark)) = reached.get(at) {
            path.push(remark);
            at = before;
        }
        path.reverse();
        if path.len() > REMARKS {
            path.drain(REMARKS - 1..path.len() - 1);
        }
        path
    }

    /// Whether the code of `function`, a raw name, is in `name`, a key.
    fn is_within(&self, function: &str, name: &str) -> bool {
        let function = names::key(function);
        function == name || !self.chain(&function, name).is_empty()
    }

    /// `None` for a frame that names no line, and whether the line is the user's.
    fn source(&self, frame: &Frame) -> Option<(Source, bool)> {
        let at = frame.file?;
        let file = self.evidence.lines.files.get(at)?;
        let users = self.files.get(at)?.users;
        if frame.line == 0 {
            return None;
        }
        let function = frame.function.and_then(|f| self.evidence.lines.functions.get(f)).cloned();
        Some((Source { file: file.clone(), line: frame.line, function }, users))
    }

    fn sources(&self, addresses: &[u64]) -> Vec<Source> {
        fn keep(list: &mut Vec<Source>, source: Source, most: usize) {
            if list.len() < most && !list.contains(&source) {
                list.push(source);
            }
        }
        let (mut own, mut outer, mut others) = (Vec::new(), Vec::new(), Vec::new());
        for &address in addresses {
            let mut frames: Vec<(Source, bool)> =
                self.evidence.lines.at(address).iter().filter_map(|frame| self.source(frame)).collect();
            let Some(at) = lead_frame(&frames) else { continue };
            let (source, users) = frames.remove(at);
            keep(if users { &mut own } else { &mut outer }, source, SOURCES);
            for (source, _) in frames {
                // Twice as many, as some can be among the leading ones too.
                keep(&mut others, source, 2 * SOURCES);
            }
        }
        let mut all = Vec::new();
        for source in own.into_iter().chain(outer).chain(others) {
            keep(&mut all, source, SOURCES);
        }
        all
    }

    fn remarks(
        &self,
        change: &Change,
        callee: Option<&str>,
        missed: bool,
        name: Option<&str>,
        addresses: &[u64],
    ) -> Vec<Remark> {
        if self.remarks.is_empty() {
            return Vec::new();
        }
        let name = name.map(names::key);
        let lines: BTreeSet<(usize, u32)> = addresses
            .iter()
            .flat_map(|&address| self.evidence.lines.at(address))
            .filter_map(|frame| Some((frame.file?, frame.line)))
            .collect();
        let mut found = Vec::new();
        for (at, line) in lines {
            let Some(file) = self.files.get(at) else { continue };
            let Some(here) = self.remarks.get(file_name(&file.path)).and_then(|by_line| by_line.get(&line)) else {
                continue;
            };
            let about: Vec<(u8, &Known)> = here
                .iter()
                .filter(|known| same_file(&file.path, &known.path))
                .filter_map(|known| Some((pass_rank(change, callee, known)?, known)))
                .collect();
            // A line of a generic function is compiled into several functions, each with remarks of its own. Where a
            // pass has spoken about this one, what it said about others says nothing here.
            let within: Vec<Option<bool>> = about
                .iter()
                .map(|(_, k)| Some(self.is_within(k.remark.function.as_deref()?, name.as_deref()?)))
                .collect();
            let spoke_here = |pass: &str| {
                about.iter().zip(&within).any(|((_, k), within)| *within == Some(true) && k.remark.pass == pass)
            };
            let about: Vec<(u8, &Known)> = about
                .iter()
                .zip(&within)
                .filter(|((_, k), within)| **within != Some(false) || !spoke_here(&k.remark.pass))
                .map(|(&entry, _)| entry)
                .collect();
            let says = |pass: &str, kind: RemarkKind| {
                about.iter().any(|(_, k)| k.remark.pass == pass && k.remark.kind == kind)
            };
            for &(pass, known) in &about {
                // A line of a library is in every loop that uses it: done and not done can be two different loops.
                let name = known.remark.pass.as_str();
                if !file.users && says(name, RemarkKind::Passed) && says(name, RemarkKind::Missed) {
                    continue;
                }
                let rank = (kind_rank(known.remark.kind, missed), pass, !file.users, known.order);
                found.push((rank, known.remark));
            }
        }
        found.sort_unstable_by_key(|&(rank, _)| rank);
        best(found.into_iter().map(|(_, remark)| remark))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Basis, CheckKind, Function, FunctionPair, Lines, PairedBy, Place, Ranges, Segment};

    const LIBRARY: &str = "/rustc/abc\\library\\core\\src\\slice\\iter\\macros.rs";
    const USER: &str = "E:\\work\\kernel\\before.rs";

    /// Address 0x10 is line 180 of the library, inlined into line 5 of the user. 0x20 is in the library only.
    fn lines() -> Lines {
        let frame = |file, line| Frame { file: Some(file), line, function: Some(0) };
        Lines {
            ranges: Ranges::of([
                (0x10, 0x14, vec![frame(0, 180), frame(1, 5)]),
                (0x20, 0x24, vec![frame(0, 7), frame(0, 9)]),
            ]),
            files: vec![LIBRARY.to_owned(), USER.to_owned()],
            functions: vec!["kernel".to_owned()],
        }
    }

    #[test]
    fn innermost_user_is_the_user_frame_nearest_the_code() {
        let frame = |file, line, function| Frame { file: Some(file), line, function: Some(function) };
        let lines = Lines {
            ranges: Ranges::of([
                (0x10, 0x14, vec![frame(0, 180, 0), frame(1, 5, 1), frame(2, 20, 2)]),
                (0x20, 0x24, vec![frame(0, 7, 0)]),
            ]),
            files: vec![LIBRARY.to_owned(), "C:\\work\\kernel.rs".to_owned(), "C:\\work\\dispatch.rs".to_owned()],
            functions: vec!["core::iter::next".to_owned(), "inner".to_owned(), "dispatch".to_owned()],
        };
        let at = |file: &str, line, function: &str| Source {
            file: file.to_owned(),
            line,
            function: Some(function.to_owned()),
        };
        assert_eq!(innermost_user(&lines, 0x10), Some(at("C:\\work\\kernel.rs", 5, "inner")));
        assert_eq!(innermost_user(&lines, 0x20), Some(at(LIBRARY, 7, "core::iter::next")));
        assert_eq!(innermost_user(&lines, 0x30), None);
    }

    fn source(file: &str, line: u32) -> Source {
        Source { file: file.to_owned(), line, function: Some("kernel".to_owned()) }
    }

    fn remark(pass: &str, kind: RemarkKind, file: &str, line: u32, message: &str) -> Remark {
        let (pass, file, message) = (pass.to_owned(), file.to_owned(), message.to_owned());
        Remark { pass, kind, file, line, column: 0, function: None, message }
    }

    fn diff(change: Change, old: u32, new: u32, old_at: Vec<u64>, new_at: Vec<u64>) -> FunctionDiff {
        let finding = Finding { change, place: Place::Main, old, new, old_at, new_at, basis: Basis::Read };
        FunctionDiff {
            given: None,
            pair: FunctionPair { old: Some(0), new: Some(0), by: PairedBy::Name },
            old_name: None,
            new_name: None,
            findings: vec![finding],
            reasons: Vec::new(),
        }
    }

    fn attached(mut one: FunctionDiff, old: &Evidence, new: &Evidence) -> Reason {
        let image = Image::default();
        attach(std::slice::from_mut(&mut one), (&image, old), (&image, new));
        one.reasons.pop().unwrap()
    }

    #[test]
    fn no_evidence_no_reasons() {
        let mut diffs = [diff(Change::Division, 1, 0, vec![0x10], vec![])];
        let (image, evidence) = (Image::default(), Evidence::default());
        attach(&mut diffs, (&image, &evidence), (&image, &evidence));
        assert!(diffs[0].reasons.is_empty());
    }

    #[test]
    fn the_users_frame_comes_first_and_else_the_outermost() {
        let old = Evidence { lines: lines(), remarks: Vec::new() };
        let check = Change::Check(CheckKind::Bounds);
        let reason = attached(diff(check.clone(), 1, 0, vec![0x10], vec![]), &old, &Evidence::default());
        assert_eq!(reason.old_source, [source(USER, 5), source(LIBRARY, 180)]);
        assert!(reason.new_source.is_empty());
        let reason = attached(diff(check, 1, 0, vec![0x20, 0x99], vec![]), &old, &Evidence::default());
        assert_eq!(reason.old_source, [source(LIBRARY, 9), source(LIBRARY, 7)]);
    }

    #[test]
    fn the_scalar_side_says_why_and_the_vector_side_what_was_done() {
        let spelled = "C:\\rust\\lib/rustlib/src/rust\\library\\core\\src\\slice\\iter\\macros.rs";
        let missed = remark("loop-vectorize", RemarkKind::Missed, spelled, 180, "loop not vectorized");
        let why = remark("loop-vectorize", RemarkKind::Analysis, "before.rs", 5, "call cannot be vectorized");
        let done = remark("loop-vectorize", RemarkKind::Passed, spelled, 180, "vectorized loop");
        let size = remark("size-info", RemarkKind::Analysis, spelled, 180, "loop-vectorize: count changed");
        let elsewhere = remark("loop-vectorize", RemarkKind::Missed, "other/macros.rs", 180, "another file");
        let old =
            Evidence { lines: lines(), remarks: vec![size, missed.clone(), elsewhere, why.clone(), missed.clone()] };
        let new = Evidence { lines: lines(), remarks: vec![done.clone()] };
        let reason = attached(diff(Change::Vector, 0, 32, vec![0x10], vec![0x10]), &old, &new);
        assert_eq!(reason.old_remarks, [why, missed]);
        assert_eq!(reason.new_remarks, [done]);
    }

    #[test]
    fn a_call_takes_the_remark_that_names_it_as_the_callee() {
        let at = |message| remark("inline", RemarkKind::Missed, USER, 5, message);
        let about = at("'mix' not inlined into 'kernel' because it should never be inlined");
        let other = at("'kernel' not inlined into 'mix'");
        let old = Evidence { lines: lines(), remarks: vec![other, about.clone()] };
        let call = Change::Call(Some("mix".to_owned()));
        let reason = attached(diff(call, 1, 0, vec![0x10], vec![]), &old, &Evidence::default());
        assert_eq!(reason.old_remarks, [about]);
        let reason = attached(diff(Change::Call(None), 1, 0, vec![0x10], vec![]), &old, &Evidence::default());
        assert!(reason.old_remarks.is_empty());
    }

    #[test]
    fn a_loop_takes_the_remarks_of_all_its_instructions() {
        // xor eax,eax; 0x1002: add eax,[rdi]; add rdi,4; 0x1008: cmp rdi,rsi; jne 0x1002; ret
        let bytes = vec![0x31, 0xc0, 0x03, 0x07, 0x48, 0x83, 0xc7, 0x04, 0x48, 0x39, 0xf7, 0x75, 0xf5, 0xc3];
        let image = Image {
            segments: vec![Segment { address: 0x1000, bytes, executable: true, writable: false }],
            functions: vec![Function { address: 0x1000, size: 14, name: None }],
            ..Image::default()
        };
        let mut lines = lines();
        let at = |address, end, line| (address, end, vec![Frame { file: Some(0), line, function: Some(0) }]);
        lines.ranges = Ranges::of([at(0x1002, 0x1004, 180), at(0x1008, 0x100b, 284)]);
        let done = remark("loop-vectorize", RemarkKind::Passed, LIBRARY, 284, "vectorized loop");
        let evidence = Evidence { lines, remarks: vec![done.clone()] };
        let mut diffs = [diff(Change::Vector, 0, 32, vec![0x1002], vec![0x1002])];
        attach(&mut diffs, (&image, &evidence), (&image, &evidence));
        let reason = &diffs[0].reasons[0];
        assert_eq!(reason.new_remarks, [done]);
        assert_eq!(reason.new_source, [source(LIBRARY, 180)]);
    }

    #[test]
    fn a_library_line_that_says_both_says_nothing() {
        let at = |kind, file, line, message| remark("loop-vectorize", kind, file, line, message);
        let remarks = vec![
            at(RemarkKind::Passed, LIBRARY, 180, "vectorized loop"),
            at(RemarkKind::Missed, LIBRARY, 180, "loop not vectorized"),
            at(RemarkKind::Analysis, LIBRARY, 180, "call cannot be vectorized"),
            at(RemarkKind::Passed, USER, 5, "vectorized loop"),
            at(RemarkKind::Missed, USER, 5, "loop not vectorized"),
        ];
        let expected = [remarks[4].clone(), remarks[3].clone()];
        let old = Evidence { lines: lines(), remarks };
        let reason = attached(diff(Change::Vector, 0, 32, vec![0x10], vec![]), &old, &Evidence::default());
        assert_eq!(reason.old_remarks, expected);
    }

    #[test]
    fn a_call_that_went_takes_the_remark_that_it_was_inlined() {
        let mix = "_RNvCs1F21stXub8a_6kernel3mix";
        let message = "'_RNvCs1F21stXub8a_6kernel3mix' inlined into 'kernel' with (cost=always)";
        let inlined = remark("inline", RemarkKind::Passed, "", 0, message);
        let mut elsewhere = inlined.clone();
        elsewhere.function = Some("other".to_owned());
        let new = Evidence { lines: Lines::default(), remarks: vec![elsewhere, inlined] };
        let mut one = diff(Change::Call(Some(mix.to_owned())), 1, 0, vec![0x10], vec![]);
        one.new_name = Some("kernel".to_owned());
        let reason = attached(one, &Evidence::default(), &new);
        let messages: Vec<&str> = reason.new_remarks.iter().map(|r| r.message.as_str()).collect();
        assert_eq!(messages, ["'kernel::mix' inlined into 'kernel' with (cost=always)"]);
        assert!(reason.old_remarks.is_empty());
    }

    #[test]
    fn names_in_messages_are_demangled() {
        let message = "at _RNvCs1F21stXub8a_6kernel3mix:1:0 in `_RNvCs1F21stXub8a_6kernel3mix.llvm.123`.";
        assert_eq!(readable(message), "at kernel::mix:1:0 in `kernel::mix`.");
        assert_eq!(readable("_ZN3foo3barEv was not inlined."), "foo::bar() was not inlined.");
        for kept in ["_Z was not inlined.", "?fYAXXZ", "_R", "", "é…"] {
            assert_eq!(readable(kept), kept);
        }
    }

    #[test]
    fn frames_that_point_nowhere_are_passed_over() {
        let mut broken = lines();
        broken.ranges = Ranges::of([(
            0x10,
            0x14,
            vec![
                Frame { file: Some(9), line: 1, function: None },
                Frame { file: None, line: 1, function: None },
                Frame { file: Some(1), line: 0, function: None },
                Frame { file: Some(1), line: 3, function: Some(9) },
            ],
        )]);
        let old = Evidence { lines: broken, remarks: vec![remark("licm", RemarkKind::Missed, "", 0, "")] };
        let reason = attached(diff(Change::FixedStore, 1, 0, vec![0x10], vec![]), &old, &Evidence::default());
        assert_eq!(reason.old_source, [Source { file: USER.to_owned(), line: 3, function: None }]);
        assert!(reason.old_remarks.is_empty());
    }

    #[test]
    fn a_pass_is_heard_only_on_what_the_finding_is_about() {
        let at = |pass, message| remark(pass, RemarkKind::Missed, USER, 5, message);
        let copies = at("regalloc", "2 virtual registers copies 6.250000e-01 total copies cost generated in function");
        let spills = at("regalloc", "1 spills 1.0e+00 total spills cost generated in loop");
        let why = "failed to move load with loop-invariant address because the loop may invalidate its value";
        let load = at("licm", why);
        let moved = at("licm", "Moving accesses to memory location out of the loop");
        let hoisted = at("licm", "hoisting getelementptr");
        let gvn = at("gvn", "load of type i32 not eliminated");
        let remarks = vec![copies, spills.clone(), load.clone(), moved.clone(), hoisted, gvn.clone()];
        let old = Evidence { lines: lines(), remarks };
        let of = |change| attached(diff(change, 1, 0, vec![0x10], vec![]), &old, &Evidence::default()).old_remarks;
        assert_eq!(of(Change::Spill), [spills]);
        assert_eq!(of(Change::FixedStore), std::slice::from_ref(&moved));
        assert_eq!(of(Change::FixedLoad), [load, moved, gvn]);
        assert!(of(Change::Check(CheckKind::Bounds)).is_empty());
    }

    #[test]
    fn a_call_inlined_into_what_was_inlined_here_is_followed() {
        let step = |callee: &str, caller: &str| {
            let message = format!("'{callee}' inlined into '{caller}' with (cost=always)");
            let mut step = remark("inline", RemarkKind::Passed, "", 0, &message);
            step.function = Some(caller.to_owned());
            step
        };
        let mut one = diff(Change::Call(Some("mix".to_owned())), 1, 0, vec![0x10], vec![]);
        one.new_name = Some("kernel".to_owned());
        let remarks = vec![step("mix", "helper"), step("helper", "mix"), step("helper", "kernel")];
        let new = Evidence { lines: Lines::default(), remarks: remarks.clone() };
        let reason = attached(one.clone(), &Evidence::default(), &new);
        assert_eq!(reason.new_remarks, [remarks[0].clone(), remarks[2].clone()]);
        // The function in between stayed a call.
        let new = Evidence { lines: Lines::default(), remarks: remarks[..2].to_vec() };
        assert!(attached(one.clone(), &Evidence::default(), &new).new_remarks.is_empty());
        let long = vec![step("mix", "a"), step("a", "b"), step("b", "c"), step("c", "kernel")];
        let new = Evidence { lines: Lines::default(), remarks: long.clone() };
        let reason = attached(one, &Evidence::default(), &new);
        assert_eq!(reason.new_remarks, [long[0].clone(), long[1].clone(), long[3].clone()]);
    }

    #[test]
    fn what_was_said_of_another_function_gives_way_to_what_was_said_of_this_one() {
        let of = |function: &str, kind, message| {
            let mut one = remark("loop-vectorize", kind, USER, 5, message);
            one.function = Some(function.to_owned());
            one
        };
        let elsewhere = of("other", RemarkKind::Passed, "vectorized loop");
        let here = of("kernel", RemarkKind::Missed, "loop not vectorized");
        let mut one = diff(Change::Vector, 0, 32, vec![0x10], vec![]);
        one.old_name = Some("kernel".to_owned());
        let old = Evidence { lines: lines(), remarks: vec![elsewhere.clone(), here.clone()] };
        assert_eq!(attached(one.clone(), &old, &Evidence::default()).old_remarks, [here]);
        // With nothing about this one, the line is all there is.
        let old = Evidence { lines: lines(), remarks: vec![elsewhere.clone()] };
        assert_eq!(attached(one, &old, &Evidence::default()).old_remarks, [elsewhere]);
    }
}
