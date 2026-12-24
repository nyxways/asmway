//! LLVM IR.

use std::collections::HashMap;

use super::Measure;

struct Block<'a> {
    label: Option<&'a str>,
    /// Labels it can go to.
    to: Vec<&'a str>,
}

pub(super) fn measure(text: &str) -> Measure {
    let mut measure = Measure::default();
    let mut blocks: Vec<Block<'_>> = Vec::new();
    for line in text.lines() {
        let code = line.trim_start_matches(' ');
        let indent = line.len() - code.len();
        if indent == 0 {
            if code.starts_with('}') && !blocks.is_empty() {
                break;
            }
            if let Some((label, after)) = name(code)
                && after.starts_with(':')
            {
                blocks.push(Block { label: Some(label), to: Vec::new() });
            }
            continue;
        }
        // Comments, metadata and debug records.
        if code.is_empty() || code.starts_with([';', '!', '#']) {
            continue;
        }
        // An instruction has two spaces before it. The further lines of a switch, invoke or landingpad have more,
        // or close a bracket.
        if indent == 2 && !code.starts_with(']') {
            if blocks.is_empty() {
                blocks.push(Block { label: None, to: Vec::new() });
            }
            instruction(code, &mut measure);
        }
        if let Some(block) = blocks.last_mut() {
            let targets = code.split("label %").skip(1).filter_map(|s| name(s).map(|(label, _)| label));
            block.to.extend(targets);
        }
    }
    measure.blocks = u32::try_from(blocks.len()).unwrap_or(u32::MAX);
    measure.loops = back_edges(&blocks);
    measure
}

/// A name without its sigil, quoted or not, and what follows it.
fn name(s: &str) -> Option<(&str, &str)> {
    if let Some(quoted) = s.strip_prefix('"') {
        return quoted.split_once('"');
    }
    let end = s.find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '$' | '.' | '_'))).unwrap_or(s.len());
    s.split_at_checked(end).filter(|(name, _)| !name.is_empty())
}

fn add(count: &mut u32) {
    *count = count.saturating_add(1);
}

fn instruction(code: &str, measure: &mut Measure) {
    let result = code.strip_prefix('%').and_then(name).and_then(|(_, after)| after.strip_prefix(" = "));
    let code = result.unwrap_or(code);
    let (mut opcode, mut operands) = code.split_once(' ').unwrap_or((code, ""));
    if matches!(opcode, "tail" | "musttail" | "notail") {
        (opcode, operands) = operands.split_once(' ').unwrap_or((operands, ""));
    }
    add(&mut measure.instructions);
    let works = match opcode {
        "load" => {
            add(&mut measure.loads);
            true
        }
        "store" => {
            add(&mut measure.stores);
            true
        }
        "sdiv" | "udiv" | "srem" | "urem" | "fdiv" | "frem" => {
            add(&mut measure.divisions);
            true
        }
        "add" | "fadd" | "sub" | "fsub" | "mul" | "fmul" | "shl" | "lshr" | "ashr" | "and" | "or" | "xor" | "fneg"
        | "icmp" | "fcmp" | "trunc" | "zext" | "sext" | "fptrunc" | "fpext" | "fptoui" | "fptosi" | "uitofp"
        | "sitofp" => true,
        "call" | "invoke" => call(operands, measure),
        _ => false,
    };
    if works {
        measure.vector = measure.vector.max(width(code));
    }
}

/// Counts what is called. True when it is an intrinsic that works on its vectors.
fn call(operands: &str, measure: &mut Measure) -> bool {
    let Some(callee) = callee(operands) else {
        return false;
    };
    let Some(intrinsic) = callee.strip_prefix("llvm.") else {
        count_call(callee, measure);
        return false;
    };
    if let Some(copy) = ["memcpy", "memmove", "memset"]
        .into_iter()
        .find(|copy| intrinsic.strip_prefix(copy).is_some_and(|rest| rest.starts_with('.')))
    {
        count_call(copy, measure);
    }
    let starts = |prefixes: &[&str]| prefixes.iter().any(|p| intrinsic.starts_with(p));
    if starts(&["masked.load.", "masked.gather.", "masked.expandload.", "vp.load.", "vp.gather."]) {
        add(&mut measure.loads);
    } else if starts(&["masked.store.", "masked.scatter.", "masked.compressstore.", "vp.store.", "vp.scatter."]) {
        add(&mut measure.stores);
    }
    !starts(&["vector.insert.", "vector.extract."])
}

fn count_call(callee: &str, measure: &mut Measure) {
    match measure.calls.get_mut(callee) {
        Some(count) => add(count),
        None => {
            measure.calls.insert(callee.to_owned(), 1);
        }
    }
}

/// The name that stands before the arguments. Empty for an indirect call, `None` for inline assembly.
fn callee(operands: &str) -> Option<&str> {
    let mut rest = operands;
    while let Some((before, from)) = rest.find(['@', '%', '"']).and_then(|at| rest.split_at_checked(at)) {
        if let Some(quoted) = from.strip_prefix('"') {
            if before.contains("asm ") {
                return None;
            }
            rest = quoted.split_once('"').map_or("", |(_, after)| after);
            continue;
        }
        let global = from.starts_with('@');
        let after_sigil = from.get(1..).unwrap_or_default();
        match name(after_sigil) {
            Some((name, after)) if after.starts_with('(') => return Some(if global { name } else { "" }),
            Some((_, after)) => rest = after,
            None => rest = after_sigil,
        }
    }
    Some("")
}

/// The widest `<N x T>` in the line, in bytes. A scalable one does not start with a number and is not counted.
fn width(code: &str) -> u32 {
    let vectors = code.split('<').skip(1).filter_map(|s| {
        let (lanes, rest) = s.split_once(" x ")?;
        let lanes: u32 = lanes.parse().ok()?;
        let (element, _) = rest.split_once('>')?;
        let bits: u32 = match element {
            "half" => 16,
            "float" => 32,
            "double" => 64,
            _ if element == "ptr" || element.starts_with("ptr ") => 64,
            _ => element.strip_prefix('i')?.parse().ok()?,
        };
        Some(lanes.checked_mul(bits)?.div_ceil(8))
    });
    vectors.max().unwrap_or(0)
}

/// The edges of a depth-first walk that go to a block on the path to where they start.
fn back_edges(blocks: &[Block<'_>]) -> u32 {
    #[derive(Clone, Copy, PartialEq)]
    enum Seen {
        No,
        OnPath,
        Done,
    }
    let numbers: HashMap<&str, usize> = blocks.iter().enumerate().filter_map(|(i, b)| Some((b.label?, i))).collect();
    let next: Vec<Vec<usize>> = blocks
        .iter()
        .map(|block| {
            let mut next: Vec<usize> = block.to.iter().filter_map(|label| numbers.get(label).copied()).collect();
            next.sort_unstable();
            next.dedup();
            next
        })
        .collect();
    let mut seen = vec![Seen::No; blocks.len()];
    let mut found = 0;
    let mut path: Vec<(usize, usize)> = Vec::new();
    for root in 0..blocks.len() {
        if seen.get(root) != Some(&Seen::No) {
            continue;
        }
        path.push((root, 0));
        while let Some((block, edge)) = path.pop() {
            if let Some(state) = seen.get_mut(block) {
                *state = Seen::OnPath;
            }
            let Some(&to) = next.get(block).and_then(|n| n.get(edge)) else {
                if let Some(state) = seen.get_mut(block) {
                    *state = Seen::Done;
                }
                continue;
            };
            path.push((block, edge + 1));
            match seen.get(to) {
                Some(Seen::No) => path.push((to, 0)),
                Some(Seen::OnPath) => add(&mut found),
                _ => {}
            }
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn calls(measure: &Measure) -> Vec<(&str, u32)> {
        measure.calls.iter().map(|(name, count)| (name.as_str(), *count)).collect()
    }

    #[test]
    fn vector_loop() {
        let m = measure(
            "; Function Attrs: nounwind
define void @kernel(ptr %0, ptr %1) unnamed_addr #0 {
  %3 = icmp eq i64 0, 0
  br label %4

4:                                                ; preds = %4, %2
  %5 = phi <16 x i32> [ zeroinitializer, %2 ], [ %7, %4 ]
    #dbg_value(<16 x i32> %5, !10, !DIExpression(), !12)
  %6 = load <8 x float>, ptr %0, align 4, !noalias !9
  %7 = fadd <8 x float> %6, %6
  %8 = shufflevector <16 x float> poison, <16 x float> poison, <16 x i32> zeroinitializer
  store <8 x float> %7, ptr %1, align 4
  br i1 %3, label %9, label %4, !llvm.loop !1

9:
  ret void
}
!1 = distinct !{!1}
",
        );
        assert_eq!(
            m,
            Measure { instructions: 9, blocks: 3, loops: 1, vector: 32, loads: 1, stores: 1, ..Measure::default() }
        );
    }

    #[test]
    fn switch_and_invoke() {
        let m = measure(
            "define void @kernel(i32 %0) personality ptr @__CxxFrameHandler3 {
start:
  br label %\"a b\"

\"a b\":                                            ; preds = %ok, %start
  switch i32 %0, label %exit [
    i32 0, label %again
    i32 1, label %again
  ]

again:
  %r = invoke noundef i32 @f(i32 %0)
          to label %ok unwind label %bad

ok:
  br label %\"a b\"

bad:
  %c = cleanuppad within none []
  cleanupret from %c unwind to caller

exit:
  ret void
}
",
        );
        assert_eq!((m.instructions, m.blocks, m.loops), (7, 6, 1));
        assert_eq!(calls(&m), [("f", 1)]);
    }

    #[test]
    fn callees() {
        let m = measure(
            "  call void @llvm.assume(i1 %1)
  call void @llvm.memset.p0.i64(ptr noundef nonnull align 4 %3, i8 0, i64 32, i1 false)
  %4 = tail call noundef range(i64 0, 9) i64 @_RNvA(i64 %2) #6
  %5 = tail call noundef i64 @_RNvA(i64 %2)
  %6 = musttail call i32 (ptr, ...) @\"?p@@Y\"(ptr @s)
  %7 = call %struct.S %5(ptr @g)
  call void inttoptr (i64 5 to ptr)(ptr @x)
  call void asm sideeffect \"nop @x(\", \"\"()
",
        );
        assert_eq!(calls(&m), [("", 2), ("?p@@Y", 1), ("_RNvA", 2), ("memset", 1)]);
        assert_eq!((m.instructions, m.blocks), (8, 1));
    }

    #[test]
    fn divisions_and_widths() {
        let m = measure(
            "  %1 = udiv i32 %0, 7
  %2 = frem <2 x double> %a, %b
  %3 = add <vscale x 4 x i32> %c, %d
  %4 = call <4 x ptr> @llvm.masked.gather.v4p0.v4p0(<4 x ptr> %p, <4 x i1> %m, <4 x ptr> poison)
  call void @llvm.masked.store.v4i32.p0(<4 x i32> %v, ptr %q, <4 x i1> %m)
",
        );
        assert_eq!((m.divisions, m.vector, m.loads, m.stores), (2, 32, 1, 1));
        assert!(m.calls.is_empty());
    }

    #[test]
    fn damaged() {
        assert_eq!(measure(""), Measure::default());
        let m = measure(
            "  %\"open = load
  call void @\"open
  %x = add <99999999999 x i64> <4294967295 x i64>
l:
  br label %",
        );
        assert_eq!((m.instructions, m.blocks, m.loops, m.vector), (4, 2, 0, 0));
        assert_eq!(calls(&m), [("", 1)]);
    }
}
