//! The result as text and as JSON.

use std::fmt::Write as _;

use serde::Serialize;

use crate::model::{Basis, Change, CheckKind, Finding, FunctionDiff, PairedBy, Place};
use crate::names;

/// For people. Functions without findings are left out.
#[must_use]
pub fn text(diffs: &[FunctionDiff]) -> String {
    let mut out = String::new();
    for diff in diffs.iter().filter(|d| !d.findings.is_empty()) {
        let _ = writeln!(out, "{}", shown(diff.new_name.as_ref().or(diff.old_name.as_ref())));
        for finding in &diff.findings {
            let _ = writeln!(out, "  {}{}", line(finding), places(finding));
        }
        out.push('\n');
    }
    if out.is_empty() {
        out.push_str("No findings.\n");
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
            "Not compared, for want of a name: {} of the old build, {new} of the new",
            counted(old, "function")
        );
    }
    out
}

/// One finding without its addresses: `-` is gone, `+` is new, `~` is another amount.
#[must_use]
pub fn line(finding: &Finding) -> String {
    let (old, new) = (finding.old, finding.new);
    // WHY: a loop that is not unrolled has one copy, and everything else that is not there counts zero.
    let none = u32::from(finding.change == Change::Unrolled);
    let sign = if old <= none {
        '+'
    } else if new <= none {
        '-'
    } else {
        '~'
    };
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
        Change::Spill => format!("{amount} spill load{s} or store{s}"),
        Change::FixedStore => format!("{amount} store{s} to a fixed address"),
        Change::EarlyExit => format!("{amount} early exit{s}"),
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

fn shown(name: Option<&String>) -> String {
    name.map_or_else(|| "a function without a name".to_owned(), |n| names::display(n))
}

fn counted(count: usize, noun: &str) -> String {
    format!("{count} {noun}{}", if count == 1 { "" } else { "s" })
}

fn places(finding: &Finding) -> String {
    let mut out = String::new();
    for (side, at) in [("old", &finding.old_at), ("new", &finding.new_at)] {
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

fn alone(diffs: &[FunctionDiff], old: bool) -> impl Iterator<Item = &FunctionDiff> {
    diffs.iter().filter(move |d| if old { d.pair.new.is_none() } else { d.pair.old.is_none() })
}

#[derive(Serialize)]
struct Document {
    /// Raised when a program that reads the document would have to change.
    format: u32,
    functions: Vec<Changed>,
    only_old: Vec<String>,
    only_new: Vec<String>,
    /// How many functions without a name have no partner.
    unnamed_old: usize,
    unnamed_new: usize,
}

#[derive(Serialize)]
struct Changed {
    name: String,
    /// Raw, for other tools.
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
}

fn row(finding: &Finding) -> Row {
    let (change, kind, callee) = match &finding.change {
        Change::Check(kind) => ("check", Some(check(*kind)), None),
        Change::Call(name) => ("call", None, Some(shown(name.as_ref()))),
        Change::Division => ("division", None, None),
        Change::Spill => ("spill", None, None),
        Change::FixedStore => ("fixed_store", None, None),
        Change::EarlyExit => ("early_exit", None, None),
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
    }
}

/// One document for programs.
#[must_use]
pub fn json(diffs: &[FunctionDiff]) -> String {
    let names = |old: bool| only(diffs, old).map(|name| names::display(name)).collect();
    let document = Document {
        format: 1,
        functions: diffs
            .iter()
            .filter(|d| !d.findings.is_empty())
            .map(|d| Changed {
                name: shown(d.new_name.as_ref().or(d.old_name.as_ref())),
                old_symbol: d.old_name.clone(),
                new_symbol: d.new_name.clone(),
                paired_by: match d.pair.by {
                    PairedBy::Name => "name",
                    PairedBy::Code => "code",
                    PairedBy::Nothing => "nothing",
                },
                findings: d.findings.iter().map(row).collect(),
            })
            .collect(),
        only_old: names(true),
        only_new: names(false),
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
        assert_eq!(l(Change::Unrolled, Place::Main, 1, 8), "+ unrolled by 8 in the main loop");
        assert_eq!(l(Change::Unrolled, Place::Main, 8, 1), "- unrolled by 8 in the main loop");
        assert_eq!(l(Change::Vector, Place::Main, 16, 32), "~ 16 -> 32-byte vectors in the main loop");
        assert_eq!(l(Change::Loops, Place::Main, 1, 2), "~ 1 -> 2 loops");
        assert_eq!(
            l(Change::Call(None), Place::Outside, 0, 2),
            "+ 2 calls to a function without a name outside the loops"
        );
    }

    #[test]
    fn documents() {
        let pair = |old, new, by| FunctionPair { old, new, by };
        let diffs = [
            FunctionDiff {
                pair: pair(Some(0), Some(0), PairedBy::Name),
                old_name: Some("kernel".into()),
                new_name: Some("kernel".into()),
                findings: vec![finding(Change::Division, Place::Main, 1, 0)],
                reasons: vec![],
            },
            FunctionDiff {
                pair: pair(Some(1), None, PairedBy::Nothing),
                old_name: Some("gone".into()),
                new_name: None,
                findings: vec![],
                reasons: vec![],
            },
            FunctionDiff {
                pair: pair(None, Some(1), PairedBy::Nothing),
                old_name: None,
                new_name: None,
                findings: vec![],
                reasons: vec![],
            },
        ];
        assert_eq!(
            text(&diffs),
            "kernel\n  - 1 division in the main loop  old 0x10 and 1 more\n\nOnly in the old build: 1 function\n\
             Not compared, for want of a name: 0 functions of the old build, 1 of the new\n"
        );
        let json: serde_json::Value = serde_json::from_str(&json(&diffs)).unwrap();
        assert_eq!(json["functions"][0]["findings"][0]["old_at"][1], "0x20");
        assert_eq!(json["only_old"][0], "gone");
        assert_eq!(json["unnamed_new"], 1);
        assert_eq!(text(&[]), "No findings.\n");
    }
}
