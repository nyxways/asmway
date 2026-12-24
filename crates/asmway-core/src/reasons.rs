//! Joins findings with source lines and remarks.

use std::collections::{BTreeSet, HashMap};

use crate::model::{Body, Change, Evidence, Finding, Frame, FunctionDiff, Image, Reason, Remark, RemarkKind, Source};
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
            Some(body) if of_whole_loops(change) => self.side.remarks(change, callee, missed, &whole_loops(body, at)),
            _ => self.side.remarks(change, callee, missed, at),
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
    const ELSEWHERE: [&str; 9] = [
        "/lib/rustlib/src/rust/",
        "/registry/src/",
        "/cargo/git/checkouts/",
        "/.cargo/git/checkouts/",
        "/program files",
        "/windows kits/",
        "/vc/tools/msvc/",
        "/vctools/",
        "/applications/xcode",
    ];
    let toolchain = path.starts_with("/rustc/") && path.contains("/library/");
    let system = ["/usr/include/", "/usr/lib/", "/usr/local/include/"].iter().any(|at| path.starts_with(at));
    !path.is_empty() && !toolchain && !system && !ELSEWHERE.iter().any(|part| path.contains(part))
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
    /// What was inlined, by the keys of the caller and the callee.
    inlined: HashMap<(String, String), Vec<&'a Remark>>,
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
        Change::EarlyExit | Change::Branch | Change::Shuffle => &["loop-vectorize"],
        Change::Check(_) => &["loop-vectorize", "licm", "gvn"],
        Change::FixedStore | Change::FixedLoad => &["licm", "gvn"],
        Change::Spill => &["regalloc"],
        Change::Call(_) => {
            let named = callee.is_some_and(|callee| known.callees.iter().any(|name| name == callee));
            return (pass == "inline" && named).then_some(0);
        }
        Change::Division => &[],
    };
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
        let mut inlined: HashMap<(String, String), Vec<&Remark>> = HashMap::new();
        // Not from the index above: a remark without a place still says what was inlined.
        for remark in &evidence.remarks {
            if remark.pass != "inline" || remark.kind != RemarkKind::Passed {
                continue;
            }
            let Some(caller) = caller(remark).map(names::key) else { continue };
            for callee in callees(&remark.message) {
                inlined.entry((caller.clone(), callee)).or_default().push(remark);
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
        let found = self.inlined.get(&(names::key(caller), callee.to_owned()));
        best(found.into_iter().flatten().copied())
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
            let lead = frames.iter().position(|(_, users)| *users).or_else(|| frames.len().checked_sub(1));
            let Some(lead) = lead else { continue };
            let (source, users) = frames.remove(lead);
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

    fn remarks(&self, change: &Change, callee: Option<&str>, missed: bool, addresses: &[u64]) -> Vec<Remark> {
        if self.remarks.is_empty() {
            return Vec::new();
        }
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
    use crate::model::{Basis, CheckKind, Function, FunctionPair, LineRange, Lines, PairedBy, Place, Segment};

    const LIBRARY: &str = "/rustc/abc\\library\\core\\src\\slice\\iter\\macros.rs";
    const USER: &str = "E:\\work\\kernel\\before.rs";

    /// Address 0x10 is line 180 of the library, inlined into line 5 of the user. 0x20 is in the library only.
    fn lines() -> Lines {
        let frame = |file, line| Frame { file: Some(file), line, function: Some(0) };
        Lines {
            ranges: vec![
                LineRange { address: 0x10, end: 0x14, frames: vec![frame(0, 180), frame(1, 5)] },
                LineRange { address: 0x20, end: 0x24, frames: vec![frame(0, 7), frame(0, 9)] },
            ],
            files: vec![LIBRARY.to_owned(), USER.to_owned()],
            functions: vec!["kernel".to_owned()],
        }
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
        let at = |address, end, line| LineRange {
            address,
            end,
            frames: vec![Frame { file: Some(0), line, function: Some(0) }],
        };
        lines.ranges = vec![at(0x1002, 0x1004, 180), at(0x1008, 0x100b, 284)];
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
        for kept in ["_ZN3foo3barEv was not inlined.", "?f@@YAXXZ", "_R", "", "é…"] {
            assert_eq!(readable(kept), kept);
        }
    }

    #[test]
    fn frames_that_point_nowhere_are_passed_over() {
        let mut broken = lines();
        broken.ranges = vec![LineRange {
            address: 0x10,
            end: 0x14,
            frames: vec![
                Frame { file: Some(9), line: 1, function: None },
                Frame { file: None, line: 1, function: None },
                Frame { file: Some(1), line: 0, function: None },
                Frame { file: Some(1), line: 3, function: Some(9) },
            ],
        }];
        let old = Evidence { lines: broken, remarks: vec![remark("licm", RemarkKind::Missed, "", 0, "")] };
        let reason = attached(diff(Change::FixedStore, 1, 0, vec![0x10], vec![]), &old, &Evidence::default());
        assert_eq!(reason.old_source, [Source { file: USER.to_owned(), line: 3, function: None }]);
        assert!(reason.old_remarks.is_empty());
    }
}
