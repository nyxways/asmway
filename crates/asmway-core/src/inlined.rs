//! What two builds of one function differ in, by the function that the code was inlined from. For a shader, which the
//! compiler makes into one function, the findings of the whole say little of where.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use crate::diff::body;
use crate::model::{Flow, Function, Image, Lines};
use crate::names;

/// The code of one inlined function, all its copies together.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Tally {
    pub(crate) instructions: u32,
    pub(crate) loops: u32,
    calls: BTreeMap<String, u32>,
}

/// Stands for the name of code whose function the debug information does not say.
pub(crate) const NO_LINE: &str = "";

/// By the raw name of the innermost function.
pub(crate) fn tally(image: &Image, function: &Function, lines: &Lines) -> BTreeMap<String, Tally> {
    let body = body(image, function);
    let from = |address: u64| {
        let name = lines.at(address).first().and_then(|frame| lines.functions.get(frame.function?));
        name.map_or_else(|| NO_LINE.to_owned(), Clone::clone)
    };
    let mut all: BTreeMap<String, Tally> = BTreeMap::new();
    for insn in &body.cfg.insns {
        let one = all.entry(from(insn.address)).or_default();
        one.instructions += 1;
        if let Flow::Call(Some(target)) = insn.flow
            && let Some(callee) = image.name_at(target)
        {
            *one.calls.entry(callee.to_owned()).or_default() += 1;
        }
    }
    // WHY: the jump back says which loop of the source it is. The values at the top of a loop are often put at the line
    // of the outermost function.
    for found in &body.loops {
        let back = found.blocks.iter().filter_map(|&block| body.cfg.blocks.get(block));
        let back = back
            .filter(|block| block.next.contains(&found.header))
            .filter_map(|block| body.cfg.insns.get(block.end.checked_sub(1)?));
        let mut back = back;
        if let Some(jump) = back.next_back() {
            all.entry(from(jump.address)).or_default().loops += 1;
        }
    }
    all
}

/// The functions of which the two builds have another amount, the largest change of instructions first. Empty when
/// there is none, or when no function is known. At most `limit` rows.
#[must_use]
pub fn text(
    (old, old_function, old_lines): (&Image, &Function, &Lines),
    (new, new_function, new_lines): (&Image, &Function, &Lines),
    limit: Option<usize>,
) -> String {
    let old = tally(old, old_function, old_lines);
    let new = tally(new, new_function, new_lines);
    let none = Tally::default();
    let names: BTreeSet<&String> = old.keys().chain(new.keys()).collect();
    let mut rows: Vec<(&String, &Tally, &Tally)> = names
        .into_iter()
        .map(|name| (name, old.get(name).unwrap_or(&none), new.get(name).unwrap_or(&none)))
        .filter(|(_, old, new)| old != new)
        .collect();
    // Without a name of a function anywhere, a row would only repeat what the findings of the whole say.
    if rows.is_empty() || old.keys().chain(new.keys()).all(|name| name.as_str() == NO_LINE) {
        return String::new();
    }
    rows.sort_by_key(|(name, old, new)| (std::cmp::Reverse(old.instructions.abs_diff(new.instructions)), *name));
    let shown = limit.unwrap_or(usize::MAX);
    let mut out = String::from("By inlined function, old -> new:\n");
    for (name, old, new) in rows.iter().take(shown) {
        let mut parts = Vec::new();
        let mut amount = |what: &str, old: u32, new: u32| {
            if old != new {
                parts.push(format!("{old} -> {new} {what}"));
            }
        };
        amount("instructions", old.instructions, new.instructions);
        amount("loops", old.loops, new.loops);
        let callees: BTreeSet<&String> = old.calls.keys().chain(new.calls.keys()).collect();
        for callee in callees {
            let count = |one: &Tally| one.calls.get(callee).copied().unwrap_or(0);
            amount(&format!("calls to {callee}"), count(old), count(new));
        }
        let name = if name.as_str() == NO_LINE { "no line".to_owned() } else { names::display(name) };
        let _ = writeln!(out, "  {name}: {}", parts.join(", "));
    }
    if rows.len() > shown {
        let _ = writeln!(out, "  and {} more; --all shows them", rows.len() - shown);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::load::{lines, load};

    fn shader(taps: usize) -> (Image, Lines) {
        let calls: String =
            (0..taps).map(|at| format!("  %a{at} = call float @dx.op.sampleLevel.f32(i32 62), !dbg !11\n")).collect();
        let text = format!(
            r#";
target triple = "dxil-ms-dx"

define void @fs_main() {{
{calls}  ret void, !dbg !10
}}

!1 = !DIFile(filename: "a.hlsl", directory: "")
!2 = distinct !DISubprogram(name: "fs_main", scope: !1, file: !1, line: 9)
!3 = distinct !DISubprogram(name: "tap", scope: !1, file: !1, line: 1)
!10 = !DILocation(line: 10, column: 1, scope: !2)
!11 = !DILocation(line: 3, column: 1, scope: !3, inlinedAt: !10)
"#
        );
        let image = load(text.as_bytes(), None).unwrap();
        let lines = lines(text.as_bytes(), None, &image).unwrap();
        (image, lines)
    }

    #[test]
    fn only_the_functions_that_differ_are_said() {
        let (old, old_lines) = shader(3);
        let (new, new_lines) = shader(1);
        let side = |image: &Image| image.functions.first().unwrap().clone();
        let text = text((&old, &side(&old), &old_lines), (&new, &side(&new), &new_lines), None);
        assert_eq!(text, "By inlined function, old -> new:\n  tap: 3 -> 1 instructions, 3 -> 1 calls to sampleLevel\n");
    }
}
