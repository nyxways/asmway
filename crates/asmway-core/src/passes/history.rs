//! Which pass changed what.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use super::dump::Step;
use super::{Measure, measure, mir};
use crate::names;

/// A text with one line for each pass that changed something worth saying. The others are left out.
#[must_use]
pub fn history(steps: &[Step]) -> String {
    listed(&told(points(steps)))
}

/// The passes of two builds side by side, from the first one where they part in something worth saying.
#[must_use]
pub fn compare(old: &[Step], new: &[Step]) -> String {
    side_by_side(&told(points(old)), &told(points(new)))
}

/// The function after one pass.
struct Point<'a> {
    pass: &'a str,
    /// `None`: the pass deleted it.
    after: Option<Measure>,
    machine: bool,
}

/// One pass that changed something worth saying.
struct Told<'a> {
    pass: &'a str,
    /// Which run of the pass, from 1, among those that changed the function.
    run: usize,
    what: String,
}

impl Told<'_> {
    fn label(&self) -> String {
        if self.run == 1 { self.pass.to_owned() } else { format!("{} ({})", self.pass, self.run) }
    }
}

fn points(steps: &[Step]) -> impl Iterator<Item = Point<'_>> {
    steps.iter().map(|step| Point {
        pass: &step.pass,
        after: (!step.code.is_empty()).then(|| measure(&step.code)),
        machine: mir::is_machine(&step.code),
    })
}

fn told<'a>(points: impl IntoIterator<Item = Point<'a>>) -> Vec<Told<'a>> {
    let mut runs: BTreeMap<&str, usize> = BTreeMap::new();
    let mut before: Option<(Measure, bool)> = None;
    let mut told = Vec::new();
    for point in points {
        let run = runs.entry(point.pass).or_default();
        *run += 1;
        // The first code there is has nothing to be compared with.
        let what = match (&before, &point.after) {
            (Some((old, machine)), Some(new)) => changes(old, new, *machine == point.machine),
            (Some(_), None) => "- the function".to_owned(),
            (None, _) => String::new(),
        };
        if !what.is_empty() {
            told.push(Told { pass: point.pass, run: *run, what });
        }
        before = point.after.map(|after| (after, point.machine));
    }
    told
}

/// Empty when nothing worth saying is different. `same_form`: both are IR, or both machine code.
fn changes(old: &Measure, new: &Measure, same_form: bool) -> String {
    let mut all = Vec::new();
    if old.vector != new.vector {
        all.push(amount(old.vector, new.vector, "-byte vectors", "-byte vectors"));
    }
    if old.loops != new.loops {
        all.push(amount(old.loops, new.loops, " loop", " loops"));
    }
    let mut calls: BTreeMap<String, (u32, u32)> = BTreeMap::new();
    for (name, count) in &old.calls {
        let sum = &mut calls.entry(names::display(name)).or_default().0;
        *sum = sum.saturating_add(*count);
    }
    for (name, count) in &new.calls {
        let sum = &mut calls.entry(names::display(name)).or_default().1;
        *sum = sum.saturating_add(*count);
    }
    for (name, (old, new)) in calls {
        if old != new {
            let one = format!(" call to {name}");
            let many = format!(" calls to {name}");
            all.push(amount(old, new, &one, &many));
        }
    }
    if old.divisions != new.divisions {
        all.push(amount(old.divisions, new.divisions, " division", " divisions"));
    }
    if old.spills != new.spills {
        all.push(amount(old.spills, new.spills, " spill load or store", " spill loads or stores"));
    }
    // IR and machine code count instructions too differently to be held against each other.
    let (fewer, more) = (old.instructions.min(new.instructions), old.instructions.max(new.instructions));
    if same_form && fewer > 0 && more >= fewer.saturating_mul(2) {
        all.push(amount(old.instructions, new.instructions, " instruction", " instructions"));
    }
    all.join(", ")
}

/// `+` is new, `-` is gone, `~` is another amount, as in the report of a diff.
fn amount(old: u32, new: u32, one: &str, many: &str) -> String {
    let noun = |count: u32| if count == 1 { one } else { many };
    if old == 0 {
        format!("+ {new}{}", noun(new))
    } else if new == 0 {
        format!("- {old}{}", noun(old))
    } else {
        format!("~ {old} -> {new}{many}")
    }
}

fn listed(told: &[Told<'_>]) -> String {
    let labels: Vec<String> = told.iter().map(Told::label).collect();
    let width = labels.iter().map(String::len).max().unwrap_or(0);
    let mut text = String::new();
    for (label, line) in labels.iter().zip(told) {
        // Writing to a String does not fail.
        let _ = writeln!(text, "{label:width$}  {}", line.what);
    }
    text
}

/// Empty when both say the same.
fn side_by_side(old: &[Told<'_>], new: &[Told<'_>]) -> String {
    // WHY: the run numbers may differ here, since a run that says nothing still counts.
    let same = old.iter().zip(new).take_while(|(a, b)| a.pass == b.pass && a.what == b.what).count();
    let mut text = String::new();
    let (before, old) = old.split_at_checked(same).unwrap_or_default();
    let new = new.get(same..).unwrap_or_default();
    if old.is_empty() && new.is_empty() {
        return text;
    }
    if let Some(last) = before.last() {
        let _ = writeln!(text, "The same up to {}", last.label());
    }
    let places: BTreeMap<(&str, usize), usize> = new.iter().enumerate().map(|(at, t)| ((t.pass, t.run), at)).collect();
    let mut next = 0;
    for line in old {
        match places.get(&(line.pass, line.run)) {
            Some(&at) if at >= next => {
                for other in new.get(next..at).unwrap_or_default() {
                    row(&mut text, None, Some(other));
                }
                row(&mut text, Some(line), new.get(at));
                next = at + 1;
            }
            _ => row(&mut text, Some(line), None),
        }
    }
    for other in new.get(next..).unwrap_or_default() {
        row(&mut text, None, Some(other));
    }
    text
}

fn row(text: &mut String, old: Option<&Told<'_>>, new: Option<&Told<'_>>) {
    let Some(named) = old.or(new) else { return };
    let _ = writeln!(text, "{}", named.label());
    match (old, new) {
        (Some(old), Some(new)) if old.what == new.what => {
            let _ = writeln!(text, "  both: {}", old.what);
        }
        _ => {
            for (side, line) in [("old", old), ("new", new)] {
                if let Some(line) = line {
                    let _ = writeln!(text, "  {side}: {}", line.what);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn point(pass: &str, after: Measure) -> Point<'_> {
        Point { pass, after: Some(after), machine: false }
    }

    fn plain() -> Measure {
        Measure { instructions: 10, loops: 1, calls: BTreeMap::from([("foo".to_owned(), 1)]), ..Measure::default() }
    }

    fn wide(vector: u32) -> Measure {
        Measure { vector, ..plain() }
    }

    #[test]
    fn a_line_for_each_pass_that_says_something() {
        let inlined = Measure { calls: BTreeMap::new(), instructions: 12, ..plain() };
        let grown = Measure { instructions: 24, vector: 32, ..inlined.clone() };
        let told = told([
            point("SROAPass", plain()),
            point("InstCombinePass", plain()),
            point("InlinerPass", inlined),
            point("InstCombinePass", grown),
            Point { pass: "GlobalDCEPass", after: None, machine: false },
        ]);
        assert_eq!(
            listed(&told),
            "InlinerPass          - 1 call to foo\n\
             InstCombinePass (2)  + 32-byte vectors, ~ 12 -> 24 instructions\n\
             GlobalDCEPass        - the function\n"
        );
    }

    #[test]
    fn words() {
        let old = Measure { instructions: 40, loops: 1, vector: 16, spills: 2, ..Measure::default() };
        let new = Measure { instructions: 20, loops: 3, vector: 32, divisions: 1, ..Measure::default() };
        assert_eq!(
            changes(&old, &new, true),
            "~ 16 -> 32-byte vectors, ~ 1 -> 3 loops, + 1 division, - 2 spill loads or stores, \
             ~ 40 -> 20 instructions"
        );
        assert_eq!(
            changes(&old, &new, false),
            "~ 16 -> 32-byte vectors, ~ 1 -> 3 loops, + 1 division, - 2 spill loads or stores"
        );
        assert_eq!(changes(&old, &old, true), "");
    }

    #[test]
    fn two_builds_from_where_they_part() {
        let none = Measure { calls: BTreeMap::new(), ..plain() };
        let old = told([
            point("A", plain()),
            point("Inline", none.clone()),
            point("Vectorize", Measure { vector: 16, ..none.clone() }),
            point("Unroll", Measure { vector: 16, loops: 2, ..none.clone() }),
        ]);
        let new = told([
            point("A", plain()),
            point("Inline", none.clone()),
            point("Vectorize", Measure { vector: 32, ..none.clone() }),
            point("SLP", Measure { vector: 32, divisions: 1, ..none.clone() }),
            point("Unroll", Measure { vector: 32, divisions: 1, loops: 2, ..none }),
        ]);
        assert_eq!(
            side_by_side(&old, &new),
            "The same up to Inline\n\
             Vectorize\n  old: + 16-byte vectors\n  new: + 32-byte vectors\n\
             SLP\n  new: + 1 division\n\
             Unroll\n  both: ~ 1 -> 2 loops\n"
        );
        assert_eq!(side_by_side(&old, &old), "");
        assert_eq!(side_by_side(&[], &[]), "");
        let from_the_start = told([point("A", plain()), point("B", wide(16))]);
        assert_eq!(side_by_side(&from_the_start, &[]), "B\n  old: + 16-byte vectors\n");
    }

    #[test]
    fn nothing_to_say() {
        assert_eq!(history(&[]), "");
        assert_eq!(compare(&[], &[]), "");
    }
}
