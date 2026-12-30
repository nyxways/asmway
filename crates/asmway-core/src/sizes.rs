//! How many instructions each function of a build has.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use crate::diff::body;
use crate::inlined::{NO_LINE, tally};
use crate::model::{Image, Lines};
use crate::{names, parallel};

struct Row {
    instructions: u64,
    loops: u64,
    name: String,
}

/// The functions with the most instructions first, at most `limit` of them. A shader is compiled into one function for
/// each entry, so its rows are the functions that the code was inlined from, where the debug information says them.
#[must_use]
pub fn text(image: &Image, lines: &Lines, limit: Option<usize>) -> String {
    let inlined = image.arch.is_shader().then(|| inlined_rows(image, lines)).flatten();
    let what = if inlined.is_some() { "inlined function" } else { "function" };
    let mut rows = inlined.unwrap_or_else(|| function_rows(image));
    rows.sort_by(|a, b| b.instructions.cmp(&a.instructions).then_with(|| a.name.cmp(&b.name)));
    let total: u64 = rows.iter().map(|row| row.instructions).sum();
    let plural = if rows.len() == 1 { "" } else { "s" };
    let mut out = format!("{total} instructions in {} {what}{plural}:\n", rows.len());
    out.push_str("  instructions   share  loops  name\n");
    let shown = limit.unwrap_or(usize::MAX);
    for row in rows.iter().take(shown) {
        let share = row.instructions as f64 * 100.0 / total.max(1) as f64;
        let _ = writeln!(out, "  {:>12}  {share:>5.1} %  {:>5}  {}", row.instructions, row.loops, row.name);
    }
    if rows.len() > shown {
        let _ = writeln!(out, "  and {} more; --all shows them", rows.len() - shown);
    }
    out
}

fn function_rows(image: &Image) -> Vec<Row> {
    let row = |at: usize| {
        let function = image.functions.get(at)?;
        let body = body(image, function);
        let name = image.title(function).unwrap_or_else(|| format!("0x{:x}", function.address));
        Some(Row { instructions: body.cfg.insns.len() as u64, loops: body.loops.len() as u64, name })
    };
    parallel::map(image.functions.len(), row).into_iter().flatten().collect()
}

/// `None` when the debug information names no function.
fn inlined_rows(image: &Image, lines: &Lines) -> Option<Vec<Row>> {
    let mut all: BTreeMap<String, (u64, u64)> = BTreeMap::new();
    for function in &image.functions {
        for (name, one) in tally(image, function, lines) {
            let sum = all.entry(name).or_default();
            sum.0 += u64::from(one.instructions);
            sum.1 += u64::from(one.loops);
        }
    }
    all.keys().any(|name| name != NO_LINE).then(|| {
        let row = |(name, (instructions, loops)): (String, (u64, u64))| {
            let name = if name == NO_LINE { "no line".to_owned() } else { names::display(&name) };
            Row { instructions, loops, name }
        };
        all.into_iter().map(row).collect()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::load::{lines, load};

    #[test]
    fn a_shader_by_the_functions_that_were_inlined() {
        let text_of_shader = r#";
target triple = "dxil-ms-dx"

define void @fs_main() {
  %a = call float @dx.op.sampleLevel.f32(i32 62), !dbg !11
  %b = call float @dx.op.sampleLevel.f32(i32 62), !dbg !11
  ret void, !dbg !10
}

!1 = !DIFile(filename: "a.hlsl", directory: "")
!2 = distinct !DISubprogram(name: "fs_main", scope: !1, file: !1, line: 9)
!3 = distinct !DISubprogram(name: "tap", scope: !1, file: !1, line: 1)
!10 = !DILocation(line: 10, column: 1, scope: !2)
!11 = !DILocation(line: 3, column: 1, scope: !3, inlinedAt: !10)
"#;
        let image = load(text_of_shader.as_bytes(), None).unwrap();
        let lines = lines(text_of_shader.as_bytes(), None, &image).unwrap();
        assert_eq!(
            text(&image, &lines, None),
            "3 instructions in 2 inlined functions:\n  instructions   share  loops  name\n\
             \x20            2   66.7 %      0  tap\n             1   33.3 %      0  fs_main\n"
        );
        // Without the lines no function is named, and the rows are those of the file.
        let plain = text(&image, &Lines::default(), Some(0));
        assert!(plain.starts_with("3 instructions in 1 function:\n"), "{plain}");
        assert!(plain.ends_with("  and 1 more; --all shows them\n"), "{plain}");
    }
}
