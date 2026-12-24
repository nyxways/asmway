//! Joins findings with source lines and remarks.

use std::collections::{BTreeSet, HashMap};

use crate::model::{Change, Evidence, Finding, Frame, FunctionDiff, Reason, Remark, RemarkKind, Source};
use crate::names;

const SOURCES: usize = 4;
const REMARKS: usize = 3;

/// Fills `reasons` of each entry: one for each finding.
pub fn attach(diffs: &mut [FunctionDiff], old: &Evidence, new: &Evidence) {
    if [old, new].iter().all(|e| e.lines.ranges.is_empty() && e.remarks.is_empty()) {
        return;
    }
    let old = Side::new(old);
    let new = Side::new(new);
    for diff in diffs {
        diff.reasons = diff.findings.iter().map(|finding| reason(finding, &old, &new)).collect();
    }
}

fn reason(finding: &Finding, old: &Side, new: &Side) -> Reason {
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
        old_source: old.sources(&finding.old_at),
        new_source: new.sources(&finding.new_at),
        old_remarks: old.remarks(&finding.change, callee.as_deref(), old_missed, &finding.old_at),
        new_remarks: new.remarks(&finding.change, callee.as_deref(), new_missed, &finding.new_at),
    }
}

/// A path in one spelling, so that two can be compared.
fn normal(path: &str) -> String {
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
fn is_users(path: &str) -> bool {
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
    !toolchain && !system && !ELSEWHERE.iter().any(|part| path.contains(part))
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
    evidence: &'a Evidence,
    /// One for each of `Lines::files`.
    files: Vec<File>,
    /// By file name, then line.
    remarks: HashMap<String, HashMap<u32, Vec<Known<'a>>>>,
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
        Change::EarlyExit => &["loop-vectorize"],
        Change::Check(_) => &["loop-vectorize", "licm", "gvn"],
        Change::FixedStore => &["licm", "gvn"],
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
    fn new(evidence: &'a Evidence) -> Self {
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
        Self { evidence, files, remarks }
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
            for known in here.iter().filter(|known| same_file(&file.path, &known.path)) {
                let Some(pass) = pass_rank(change, callee, known) else { continue };
                let rank = (kind_rank(known.remark.kind, missed), pass, !file.users, known.order);
                found.push((rank, known.remark));
            }
        }
        found.sort_unstable_by_key(|&(rank, _)| rank);
        let mut best: Vec<Remark> = Vec::new();
        for (_, remark) in found {
            let said = |b: &Remark| b.pass == remark.pass && b.kind == remark.kind && b.message == remark.message;
            if best.len() < REMARKS && !best.iter().any(said) {
                best.push(remark.clone());
            }
        }
        best
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Basis, CheckKind, FunctionPair, LineRange, Lines, PairedBy, Place};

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
        attach(std::slice::from_mut(&mut one), old, new);
        one.reasons.pop().unwrap()
    }

    #[test]
    fn no_evidence_no_reasons() {
        let mut diffs = [diff(Change::Division, 1, 0, vec![0x10], vec![])];
        attach(&mut diffs, &Evidence::default(), &Evidence::default());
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
