//! The result as text and as JSON.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use serde::Serialize;

use crate::model::{
    Basis, Change, CheckKind, Finding, FunctionDiff, PairedBy, Place, Reason, Remark, RemarkKind, Source,
};
use crate::names;
use crate::run::shares::Profile;

/// How many findings of one function are shown when there is a limit.
const FINDINGS_SHOWN: usize = 12;

/// For people. Functions without findings are left out. At most `limit` functions are shown, the first ones. With a
/// profile of the old build, its first lines come first, and each finding has its share of the time.
#[must_use]
pub fn text(diffs: &[FunctionDiff], limit: Option<usize>, profile: Option<&Profile>) -> String {
    let mut out = String::new();
    let files = files(diffs);
    let changed = || diffs.iter().filter(|d| !d.findings.is_empty());
    let most_functions = limit.unwrap_or(usize::MAX);
    let most_findings = if limit.is_some() { FINDINGS_SHOWN } else { usize::MAX };
    for diff in changed().take(most_functions) {
        let _ = writeln!(out, "{}", title(diff));
        let groups = merged(diff);
        for group in groups.iter().take(most_findings) {
            let times = if group.count > 1 { format!(", {} times", group.count) } else { String::new() };
            let share = profile.and_then(|p| p.of_finding(&group.old_at).map(|n| p.percent_of(n)));
            let text = share.map_or_else(|| group.text.clone(), |share| format!("{share}  {}", group.text));
            let _ = writeln!(out, "  {text}{times}{}", places(&group.old_at, &group.new_at));
            if let Some(reason) = group.reason {
                explain(&mut out, group.finding, reason, &files);
            }
        }
        let hidden: usize = groups.iter().skip(most_findings).map(|g| g.count).sum();
        if hidden > 0 {
            let _ = writeln!(out, "  and {hidden} more");
        }
        out.push('\n');
    }
    let left = changed().count().saturating_sub(most_functions);
    if left > 0 {
        let _ = writeln!(out, "{} with findings; --all shows them", counted(left, "more function"));
    }
    let compared = compared(diffs);
    if unknown_mostly(diffs) {
        let _ = writeln!(out, "Compared only {}.", counted(compared, "function"));
    } else if out.is_empty() {
        let _ = writeln!(out, "No findings in {}.", counted(compared, "function"));
    }
    for (side, old) in [("old", true), ("new", false)] {
        let count = only(diffs, old).count();
        if count > 0 {
            let _ = writeln!(out, "Only in the {side} build: {}", counted(count, "function"));
        }
    }
    let (old, new) = (unknown(diffs, true), unknown(diffs, false));
    if old > 0 || new > 0 {
        let _ = writeln!(
            out,
            "Not compared, because they have no name: {} of the old build, {new} of the new",
            counted(old, "function")
        );
    }
    format!("{}{out}", profile.map(Profile::head).unwrap_or_default())
}

/// One finding without its addresses: `-` is gone, `+` is new, `~` is another amount.
#[must_use]
pub fn line(finding: &Finding) -> String {
    let (old, new) = (finding.old, finding.new);
    let sign = sign(finding);
    let amount = match sign {
        '+' => new.to_string(),
        '-' => old.to_string(),
        _ => format!("{old} -> {new}"),
    };
    let many = sign == '~' || old.max(new) != 1;
    let s = if many { "s" } else { "" };
    let what = match &finding.change {
        Change::Check(kind) => format!("{amount} {} check{s}", check(*kind)),
        Change::Call(name) => format!("{amount} call{s} to {}", shown(name.as_ref())),
        Change::Division => format!("{amount} division{s}"),
        Change::FloatDivision => format!("{amount} float division{s}"),
        Change::Spill => format!("{amount} spill load{s} or store{s}"),
        Change::FixedStore => format!("{amount} store{s} to a fixed address"),
        Change::EarlyExit => format!("{amount} early exit{s}"),
        Change::Branch => format!("{amount} branch{}", if s.is_empty() { "" } else { "es" }),
        Change::Shuffle => format!("{amount} shuffle{s}"),
        Change::FixedLoad => format!("{amount} load{s} from a fixed address"),
        Change::Convert => format!("{amount} scalar conversion{s}"),
        // No count: compilers ask some of these compares in vector registers, where they are not seen.
        Change::OverlapTest => "overlap test".to_owned(),
        Change::Vector => format!("{amount}-byte vectors"),
        Change::Unrolled => format!("unrolled by {amount}"),
        Change::Loops => format!("{amount} loop{s}"),
    };
    let place = match (&finding.change, finding.place) {
        (Change::Loops, _) => "",
        (_, Place::Main) => " in the main loop",
        (_, Place::Rest) => " in the loop for the rest",
        (_, Place::Outside) => " outside the loops",
    };
    let basis = match finding.basis {
        Basis::Read => "",
        Basis::Inferred => " (inferred)",
    };
    format!("{sign} {what}{place}{basis}")
}

fn sign(finding: &Finding) -> char {
    // WHY: a loop that is not unrolled has one copy, and everything else that is not there counts zero.
    let none = u32::from(finding.change == Change::Unrolled);
    if finding.old <= none {
        '+'
    } else if finding.new <= none {
        '-'
    } else {
        '~'
    }
}

/// Findings of one function that read the same.
struct Group<'a> {
    text: String,
    count: usize,
    old_at: Vec<u64>,
    new_at: Vec<u64>,
    /// The first one, and its reason.
    finding: &'a Finding,
    reason: Option<&'a Reason>,
}

/// In the order in which each text comes first.
fn merged(diff: &FunctionDiff) -> Vec<Group<'_>> {
    let mut groups: Vec<Group<'_>> = Vec::new();
    let mut by_text = BTreeMap::new();
    for (index, finding) in diff.findings.iter().enumerate() {
        let text = line(finding);
        let at = *by_text.entry(text.clone()).or_insert(groups.len());
        if let Some(group) = groups.get_mut(at) {
            group.count += 1;
            group.old_at.extend_from_slice(&finding.old_at);
            group.new_at.extend_from_slice(&finding.new_at);
        } else {
            groups.push(Group {
                text,
                count: 1,
                old_at: finding.old_at.clone(),
                new_at: finding.new_at.clone(),
                finding,
                reason: diff.reasons.get(index),
            });
        }
    }
    groups
}

/// The source files of all reasons, by their name without folders.
type Files<'a> = BTreeMap<&'a str, BTreeSet<&'a str>>;

fn file_name(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

fn files(diffs: &[FunctionDiff]) -> Files<'_> {
    let mut files = Files::new();
    for reason in diffs.iter().flat_map(|d| &d.reasons) {
        for source in reason.old_source.iter().chain(&reason.new_source) {
            files.entry(file_name(&source.file)).or_default().insert(&source.file);
        }
    }
    files
}

/// What to show of the two sides of a finding, each with the word that tells them apart where that is needed.
fn sides<T: PartialEq>(finding: &Finding, old: Option<T>, new: Option<T>) -> [Option<(&'static str, T)>; 2] {
    match sign(finding) {
        '+' => [new.map(|n| ("", n)), None],
        '-' => [old.map(|o| ("", o)), None],
        _ if old == new => [old.map(|o| ("", o)), None],
        _ => [old.map(|o| ("old ", o)), new.map(|n| ("new ", n))],
    }
}

/// The source line and the remark under a finding.
fn explain(out: &mut String, finding: &Finding, reason: &Reason, files: &Files<'_>) {
    for (side, source) in sides(finding, reason.old_source.first(), reason.new_source.first()).into_iter().flatten() {
        let name = file_name(&source.file);
        let file = if files.get(name).is_some_and(|paths| paths.len() == 1) { name } else { &source.file };
        let _ = write!(out, "    {side}{file}");
        if source.line > 0 {
            let _ = write!(out, ":{}", source.line);
        }
        if let Some(function) = &source.function {
            let _ = write!(out, " in {}", names::display(function));
        }
        out.push('\n');
    }
    let said = |remarks: &[Remark]| {
        remarks.first().map(|r| {
            // A message of more than one line would look like lines of the report.
            let message = r.message.lines().collect::<Vec<_>>().join(" ");
            if message.is_empty() { r.pass.clone() } else { format!("{}: {message}", r.pass) }
        })
    };
    for (side, remark) in sides(finding, said(&reason.old_remarks), said(&reason.new_remarks)).into_iter().flatten() {
        let _ = writeln!(out, "    {side}{remark}");
    }
}

fn check(kind: CheckKind) -> &'static str {
    match kind {
        CheckKind::Bounds => "bounds",
        CheckKind::Slice => "slice range",
        CheckKind::Unwrap => "unwrap",
        CheckKind::Arithmetic => "arithmetic",
        CheckKind::Allocation => "allocation",
        CheckKind::Other => "other",
    }
}

fn title(diff: &FunctionDiff) -> String {
    diff.given.clone().unwrap_or_else(|| shown(diff.new_name.as_ref().or(diff.old_name.as_ref())))
}

fn shown(name: Option<&String>) -> String {
    name.map_or_else(|| "a function without a name".to_owned(), |n| names::display(n))
}

fn counted(count: usize, noun: &str) -> String {
    format!("{count} {noun}{}", if count == 1 { "" } else { "s" })
}

fn places(old_at: &[u64], new_at: &[u64]) -> String {
    let mut out = String::new();
    for (side, at) in [("old", old_at), ("new", new_at)] {
        if let Some(first) = at.first() {
            let _ = write!(out, "  {side} {first:#x}");
            if at.len() > 1 {
                let _ = write!(out, " and {} more", at.len() - 1);
            }
        }
    }
    out
}

/// The names of the functions that only one build has.
fn only(diffs: &[FunctionDiff], old: bool) -> impl Iterator<Item = &String> {
    alone(diffs, old).filter_map(move |d| if old { d.old_name.as_ref() } else { d.new_name.as_ref() })
}

/// How many functions without a name have no partner. The other build may well have them.
fn unknown(diffs: &[FunctionDiff], old: bool) -> usize {
    alone(diffs, old).count() - only(diffs, old).count()
}

fn compared(diffs: &[FunctionDiff]) -> usize {
    diffs.iter().filter(|d| d.pair.old.is_some() && d.pair.new.is_some()).count()
}

/// Whether most functions of a build could not be compared because they have no name.
#[must_use]
pub fn unknown_mostly(diffs: &[FunctionDiff]) -> bool {
    [true, false].into_iter().any(|old| {
        let all = diffs.iter().filter(|d| if old { d.pair.old.is_some() } else { d.pair.new.is_some() }).count();
        unknown(diffs, old) > all / 2
    })
}

fn alone(diffs: &[FunctionDiff], old: bool) -> impl Iterator<Item = &FunctionDiff> {
    diffs.iter().filter(move |d| if old { d.pair.new.is_none() } else { d.pair.old.is_none() })
}

#[derive(Serialize)]
struct Document {
    /// Raised when a program that reads the document would have to change.
    format: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    profile: Option<ProfileRow>,
    functions: Vec<Changed>,
    only_old: Vec<String>,
    only_new: Vec<String>,
    compared: usize,
    /// How many functions without a name have no partner.
    unnamed_old: usize,
    unnamed_new: usize,
}

#[derive(Serialize)]
struct ProfileRow {
    samples: u64,
    /// Whether there are enough samples for the shares to tell.
    enough: bool,
    /// Whether the profile was saved from the old build. Without it, no finding has a share.
    same_build: bool,
}

#[derive(Serialize)]
struct Changed {
    name: String,
    /// Not demangled, for other tools.
    old_symbol: Option<String>,
    new_symbol: Option<String>,
    paired_by: &'static str,
    findings: Vec<Row>,
}

#[derive(Serialize)]
struct Row {
    change: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    check: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    callee: Option<String>,
    place: &'static str,
    old: u32,
    new: u32,
    old_at: Vec<String>,
    new_at: Vec<String>,
    basis: &'static str,
    text: String,
    /// Of the time of the old build, from 0 to 1.
    #[serde(skip_serializing_if = "Option::is_none")]
    share: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sources: Option<Sides<SourceRow>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    remarks: Option<Sides<RemarkRow>>,
}

#[derive(Serialize)]
struct Sides<T> {
    old: Vec<T>,
    new: Vec<T>,
}

#[derive(Serialize)]
struct SourceRow {
    file: String,
    line: u32,
    function: Option<String>,
}

#[derive(Serialize)]
struct RemarkRow {
    pass: String,
    kind: &'static str,
    file: String,
    line: u32,
    column: u32,
    function: Option<String>,
    message: String,
}

fn source_row(source: &Source) -> SourceRow {
    SourceRow { file: source.file.clone(), line: source.line, function: source.function.clone() }
}

fn remark_row(remark: &Remark) -> RemarkRow {
    RemarkRow {
        pass: remark.pass.clone(),
        kind: match remark.kind {
            RemarkKind::Passed => "passed",
            RemarkKind::Missed => "missed",
            RemarkKind::Analysis => "analysis",
        },
        file: remark.file.clone(),
        line: remark.line,
        column: remark.column,
        function: remark.function.clone(),
        message: remark.message.clone(),
    }
}

fn row(finding: &Finding, reason: Option<&Reason>, profile: Option<&Profile>) -> Row {
    let (change, kind, callee) = match &finding.change {
        Change::Check(kind) => ("check", Some(check(*kind)), None),
        Change::Call(name) => ("call", None, Some(shown(name.as_ref()))),
        Change::Division => ("division", None, None),
        Change::FloatDivision => ("float_division", None, None),
        Change::Spill => ("spill", None, None),
        Change::FixedStore => ("fixed_store", None, None),
        Change::EarlyExit => ("early_exit", None, None),
        Change::Branch => ("branch", None, None),
        Change::Shuffle => ("shuffle", None, None),
        Change::FixedLoad => ("fixed_load", None, None),
        Change::Convert => ("scalar_conversion", None, None),
        Change::OverlapTest => ("overlap_test", None, None),
        Change::Vector => ("vector_bytes", None, None),
        Change::Unrolled => ("unrolled", None, None),
        Change::Loops => ("loops", None, None),
    };
    // WHY: JSON numbers lose the low bits of an address in many readers.
    let hex = |at: &[u64]| at.iter().map(|a| format!("{a:#x}")).collect();
    Row {
        change,
        check: kind,
        callee,
        place: match finding.place {
            Place::Main => "main_loop",
            Place::Rest => "rest_loop",
            Place::Outside => "outside",
        },
        old: finding.old,
        new: finding.new,
        old_at: hex(&finding.old_at),
        new_at: hex(&finding.new_at),
        basis: match finding.basis {
            Basis::Read => "read",
            Basis::Inferred => "inferred",
        },
        text: line(finding),
        share: profile.and_then(|p| p.of_finding(&finding.old_at).map(|n| p.fraction(n))),
        sources: reason.map(|r| Sides {
            old: r.old_source.iter().map(source_row).collect(),
            new: r.new_source.iter().map(source_row).collect(),
        }),
        remarks: reason.map(|r| Sides {
            old: r.old_remarks.iter().map(remark_row).collect(),
            new: r.new_remarks.iter().map(remark_row).collect(),
        }),
    }
}

/// One document for programs.
#[must_use]
pub fn json(diffs: &[FunctionDiff], profile: Option<&Profile>) -> String {
    let names = |old: bool| only(diffs, old).map(|name| names::display(name)).collect();
    let document = Document {
        format: 1,
        profile: profile.map(|p| ProfileRow {
            samples: u64::try_from(p.total).unwrap_or(u64::MAX),
            enough: p.enough(),
            same_build: p.same_build,
        }),
        functions: diffs
            .iter()
            .filter(|d| !d.findings.is_empty())
            .map(|d| Changed {
                name: title(d),
                old_symbol: d.old_name.clone(),
                new_symbol: d.new_name.clone(),
                paired_by: match d.pair.by {
                    PairedBy::Name => "name",
                    PairedBy::Code => "code",
                    PairedBy::Nothing => "nothing",
                },
                findings: d.findings.iter().enumerate().map(|(i, f)| row(f, d.reasons.get(i), profile)).collect(),
            })
            .collect(),
        only_old: names(true),
        only_new: names(false),
        compared: compared(diffs),
        unnamed_old: unknown(diffs, true),
        unnamed_new: unknown(diffs, false),
    };
    // WHY: only maps with keys that are no strings and failing writers give an error, and neither is here.
    serde_json::to_string_pretty(&document).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::FunctionPair;

    fn finding(change: Change, place: Place, old: u32, new: u32) -> Finding {
        Finding { change, place, old, new, old_at: vec![0x10, 0x20], new_at: vec![], basis: Basis::Read }
    }

    #[test]
    fn lines() {
        let l = |c, p, o, n| line(&finding(c, p, o, n));
        assert_eq!(l(Change::Check(CheckKind::Bounds), Place::Main, 1, 0), "- 1 bounds check in the main loop");
        assert_eq!(l(Change::Division, Place::Rest, 2, 1), "~ 2 -> 1 divisions in the loop for the rest");
        assert_eq!(l(Change::FloatDivision, Place::Main, 0, 1), "+ 1 float division in the main loop");
        assert_eq!(l(Change::FloatDivision, Place::Rest, 2, 0), "- 2 float divisions in the loop for the rest");
        assert_eq!(l(Change::Unrolled, Place::Main, 1, 8), "+ unrolled by 8 in the main loop");
        assert_eq!(l(Change::Unrolled, Place::Main, 8, 1), "- unrolled by 8 in the main loop");
        assert_eq!(l(Change::Vector, Place::Main, 16, 32), "~ 16 -> 32-byte vectors in the main loop");
        assert_eq!(l(Change::Loops, Place::Main, 1, 2), "~ 1 -> 2 loops");
        assert_eq!(l(Change::Branch, Place::Main, 2, 0), "- 2 branches in the main loop");
        assert_eq!(l(Change::Branch, Place::Main, 0, 1), "+ 1 branch in the main loop");
        assert_eq!(l(Change::Shuffle, Place::Main, 17, 0), "- 17 shuffles in the main loop");
        assert_eq!(l(Change::Convert, Place::Main, 8, 0), "- 8 scalar conversions in the main loop");
        assert_eq!(l(Change::Convert, Place::Main, 0, 1), "+ 1 scalar conversion in the main loop");
        assert_eq!(l(Change::OverlapTest, Place::Outside, 1, 0), "- overlap test outside the loops");
        assert_eq!(l(Change::OverlapTest, Place::Outside, 0, 1), "+ overlap test outside the loops");
        assert_eq!(l(Change::FixedLoad, Place::Rest, 1, 0), "- 1 load from a fixed address in the loop for the rest");
        assert_eq!(
            l(Change::Call(None), Place::Outside, 0, 2),
            "+ 2 calls to a function without a name outside the loops"
        );
    }

    #[test]
    fn a_build_without_names_is_not_called_the_same() {
        let one = |old, new, name: Option<&str>| FunctionDiff {
            given: None,
            pair: FunctionPair { old, new, by: PairedBy::Nothing },
            old_name: name.map(str::to_owned),
            new_name: name.map(str::to_owned),
            findings: vec![],
            reasons: vec![],
        };
        let mut diffs = vec![one(Some(0), Some(0), Some("f")), one(Some(1), None, None)];
        assert!(!unknown_mostly(&diffs));
        diffs.push(one(Some(2), None, None));
        assert!(unknown_mostly(&diffs));
        assert_eq!(
            text(&diffs, None, None),
            "Compared only 1 function.\nNot compared, because they have no name: 2 functions of the old build, 0 of the new\n"
        );
    }

    #[test]
    fn documents() {
        let pair = |old, new, by| FunctionPair { old, new, by };
        let diffs = [
            FunctionDiff {
                given: None,
                pair: pair(Some(0), Some(0), PairedBy::Name),
                old_name: Some("kernel".into()),
                new_name: Some("kernel".into()),
                findings: vec![finding(Change::Division, Place::Main, 1, 0)],
                reasons: vec![],
            },
            FunctionDiff {
                given: None,
                pair: pair(Some(1), None, PairedBy::Nothing),
                old_name: Some("gone".into()),
                new_name: None,
                findings: vec![],
                reasons: vec![],
            },
            FunctionDiff {
                given: None,
                pair: pair(None, Some(1), PairedBy::Nothing),
                old_name: None,
                new_name: None,
                findings: vec![],
                reasons: vec![],
            },
        ];
        assert_eq!(
            text(&diffs, None, None),
            "kernel\n  - 1 division in the main loop  old 0x10 and 1 more\n\nOnly in the old build: 1 function\n\
             Not compared, because they have no name: 0 functions of the old build, 1 of the new\n"
        );
        let json: serde_json::Value = serde_json::from_str(&json(&diffs, None)).unwrap();
        assert_eq!(json["functions"][0]["findings"][0]["old_at"][1], "0x20");
        assert_eq!(json["only_old"][0], "gone");
        assert_eq!(json["unnamed_new"], 1);
        assert!(json["functions"][0]["findings"][0].get("sources").is_none());
        assert_eq!(json["compared"], 1);
        assert_eq!(text(&[], None, None), "No findings in 0 functions.\n");
    }

    fn diff(findings: Vec<Finding>, reasons: Vec<Reason>) -> FunctionDiff {
        FunctionDiff {
            given: None,
            pair: FunctionPair { old: Some(0), new: Some(0), by: PairedBy::Name },
            old_name: Some("kernel".into()),
            new_name: Some("kernel".into()),
            findings,
            reasons,
        }
    }

    fn source(file: &str, line: u32, function: Option<&str>) -> Source {
        Source { file: file.into(), line, function: function.map(str::to_owned) }
    }

    fn remark(message: &str) -> Remark {
        Remark {
            pass: "loop-vectorize".into(),
            kind: RemarkKind::Missed,
            file: String::new(),
            line: 0,
            column: 0,
            function: None,
            message: message.into(),
        }
    }

    #[test]
    fn equal_lines_are_counted() {
        let mut loops = finding(Change::Loops, Place::Main, 0, 1);
        loops.basis = Basis::Inferred;
        let diffs = [diff(vec![loops.clone(), loops.clone(), loops], vec![])];
        assert_eq!(text(&diffs, None, None), "kernel\n  + 1 loop (inferred), 3 times  old 0x10 and 5 more\n\n");
    }

    #[test]
    fn a_limit_cuts_functions_and_findings() {
        let many = (1..=14).map(|n| finding(Change::Division, Place::Main, 0, n)).collect();
        let one = vec![finding(Change::Division, Place::Main, 1, 0)];
        let diffs = [diff(many, vec![]), diff(one, vec![])];
        let short = text(&diffs, Some(1), None);
        assert!(short.ends_with("\n  and 2 more\n\n1 more function with findings; --all shows them\n"), "{short}");
        assert_eq!(short.lines().count(), 16);
        assert_eq!(text(&diffs, Some(0), None), "2 more functions with findings; --all shows them\n");
        assert_eq!(text(&diffs, None, None).lines().count(), 19);
    }

    #[test]
    fn reasons_are_those_of_the_side_that_matters() {
        let reason = Reason {
            old_source: vec![source("C:\\a\\before.rs", 7, Some("kernel"))],
            new_source: vec![source("C:\\a\\after.rs", 9, Some("kernel"))],
            old_remarks: vec![remark("not vectorized")],
            new_remarks: vec![remark("vectorized")],
        };
        let gone = diff(vec![finding(Change::Division, Place::Main, 1, 0)], vec![reason.clone()]);
        assert_eq!(
            text(&[gone], None, None),
            "kernel\n  - 1 division in the main loop  old 0x10 and 1 more\n    before.rs:7 in kernel\n    \
             loop-vectorize: not vectorized\n\n"
        );
        let new = diff(vec![finding(Change::Division, Place::Main, 0, 1)], vec![reason]);
        assert!(text(&[new], None, None).ends_with("    after.rs:9 in kernel\n    loop-vectorize: vectorized\n\n"));
    }

    #[test]
    fn a_change_of_amount_shows_both_sides_when_they_differ() {
        let reason = Reason {
            old_source: vec![source("x/lib.rs", 3, None)],
            new_source: vec![source("y/lib.rs", 0, Some("f"))],
            old_remarks: vec![remark("same\nthing")],
            new_remarks: vec![remark("same\nthing")],
        };
        let diffs = [diff(vec![finding(Change::Division, Place::Main, 2, 1)], vec![reason])];
        let out = text(&diffs, None, None);
        assert!(
            out.ends_with("    old x/lib.rs:3\n    new y/lib.rs in f\n    loop-vectorize: same thing\n\n"),
            "{out}"
        );
        let json: serde_json::Value = serde_json::from_str(&json(&diffs, None)).unwrap();
        let row = &json["functions"][0]["findings"][0];
        assert_eq!(json["format"], 1);
        assert_eq!(row["sources"]["old"][0]["line"], 3);
        assert_eq!(row["sources"]["new"][0]["function"], "f");
        assert_eq!(row["remarks"]["new"][0]["kind"], "missed");
    }

    #[test]
    fn shares_of_the_old_build_lead_each_finding() {
        use crate::run::profile::Samples;
        use std::time::Duration;

        let diffs = [diff(vec![finding(Change::Branch, Place::Main, 1, 0)], vec![])];
        let samples = Samples { at: [(0x10, 30)].into(), elsewhere: [("a.dll".to_owned(), 70)].into() };
        let mut profile = Profile::new(&samples, 0, Duration::from_secs(1), true);
        profile.around = [(0x10, vec![(0x10, 0x14)])].into();
        let expected = concat!(
            "profile: 100 samples, 1,000 ms of processor time\nkernel\n",
            "   30.0 %  - 1 branch in the main loop  old 0x10 and 1 more\n\n"
        );
        assert_eq!(text(&diffs, None, Some(&profile)), expected);
        let row: serde_json::Value = serde_json::from_str(&json(&diffs, Some(&profile))).unwrap();
        assert_eq!(row["profile"], serde_json::json!({ "samples": 100, "enough": true, "same_build": true }));
        assert_eq!(row["functions"][0]["findings"][0]["share"], serde_json::json!(0.3));
        let other = Profile::new(&samples, 0, Duration::from_secs(1), false);
        let json: serde_json::Value = serde_json::from_str(&json(&diffs, Some(&other))).unwrap();
        assert_eq!(json["profile"]["same_build"], serde_json::json!(false));
        assert!(json["functions"][0]["findings"][0].get("share").is_none());
    }
}
