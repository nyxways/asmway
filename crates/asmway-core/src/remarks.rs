//! The remarks of a compiler, from its output.

use std::iter::Peekable;

use crate::model::{Remark, RemarkKind};

type Input<'a> = Peekable<std::str::Lines<'a>>;

/// Everything that is a remark; other text is skipped. Reads what `rustc -C remark` prints, what `clang -Rpass` prints,
/// and the YAML of `-fsave-optimization-record`. In the order of the text.
#[must_use]
pub fn parse(text: &str) -> Vec<Remark> {
    let mut lines = text.trim_start_matches('\u{feff}').lines().peekable();
    let mut remarks = Vec::new();
    while let Some(line) = lines.next() {
        let remark = if let Some(tag) = line.strip_prefix("--- !") {
            yaml(tag, &mut lines)
        } else if let Some(note) = line.strip_prefix("note: ") {
            rustc(note, &mut lines)
        } else {
            clang(line, &mut lines)
        };
        remarks.extend(remark.filter(says_something));
    }
    remarks
}

/// Instruction counts and frame sizes are in the machine code itself; only spills are worth keeping.
fn says_something(remark: &Remark) -> bool {
    !matches!(remark.pass.as_str(), "size-info" | "prologepilog" | "asm-printer") || remark.message.contains("spill")
}

fn known_file(file: &str) -> String {
    // LLVM writes <unknown file> or <unknown>.
    if file.starts_with('<') { String::new() } else { file.to_owned() }
}

fn text_remark(pass: &str, kind: RemarkKind, file: &str, line: u32, column: u32, message: &str) -> Remark {
    let message = message.trim();
    Remark {
        pass: pass.to_owned(),
        kind,
        file: known_file(file),
        line,
        column,
        function: function_in(pass, message),
        message: message.to_owned(),
    }
}

/// The function that was compiled, where the words of a message name it.
fn function_in(pass: &str, message: &str) -> Option<String> {
    let name = match pass {
        "inline" => {
            let (_, rest) = message.split_once("inlined into ")?;
            match rest.strip_prefix('\'') {
                Some(quoted) => quoted.split_once('\'')?.0,
                None => rest.split_once(' ')?.0,
            }
        }
        "stack-frame-layout" => message.strip_prefix("Function: ")?.lines().next()?,
        _ => message.split_once("(in function: ")?.1.strip_suffix(')')?,
    };
    (!name.is_empty()).then(|| name.to_owned())
}

/// The digits at the start of `text` and what follows them.
fn number(text: &str) -> Option<(u32, &str)> {
    let end = text.find(|c: char| !c.is_ascii_digit()).unwrap_or(text.len());
    let (digits, rest) = text.split_at_checked(end)?;
    Some((digits.parse().ok()?, rest))
}

/// `FILE:LINE:COL REST`. The file may have colons and spaces of its own.
fn location(note: &str) -> Option<(&str, u32, u32, &str)> {
    note.match_indices(':').find_map(|(at, _)| {
        let (file, tail) = note.split_at_checked(at)?;
        let (line, tail) = number(tail.strip_prefix(':')?)?;
        let (column, tail) = number(tail.strip_prefix(':')?)?;
        Some((file, line, column, tail.strip_prefix(' ')?))
    })
}

fn rustc(note: &str, lines: &mut Input<'_>) -> Option<Remark> {
    let (file, line, column, rest) = location(note)?;
    let (pass, rest) = rest.split_once(" (")?;
    let (kind, first) = rest.split_once("):")?;
    if pass.is_empty() || pass.contains(' ') {
        return None;
    }
    let kind = match kind {
        "success" => RemarkKind::Passed,
        "missed" | "failure" => RemarkKind::Missed,
        "other" => RemarkKind::Analysis,
        kind if kind.starts_with("analysis") => RemarkKind::Analysis,
        _ => return None,
    };
    let mut message = first.to_owned();
    // rustc indents the further lines of a message by the width of "note: ".
    while let Some(more) = lines.next_if(|l| l.starts_with("      ")) {
        message.push('\n');
        message.push_str(more.strip_prefix("      ").unwrap_or(more));
    }
    Some(text_remark(pass, kind, file, line, column, &message))
}

/// The text before the flag at the end of a line of clang, the kind and the pass.
fn flag(line: &str) -> Option<(&str, RemarkKind, &str)> {
    let (text, flag) = line.strip_suffix(']')?.rsplit_once('[')?;
    let (name, pass) = flag.split_once('=')?;
    let kind = match name {
        "-Rpass" => RemarkKind::Passed,
        "-Rpass-missed" | "-Wpass-failed" => RemarkKind::Missed,
        "-Rpass-analysis" => RemarkKind::Analysis,
        _ => return None,
    };
    Some((text.trim_end(), kind, pass))
}

fn starts_a_diagnostic(line: &str) -> bool {
    line.starts_with("note: ")
        || line.starts_with("--- !")
        || [": remark:", ": note: ", ": warning: ", ": error: "].iter().any(|mark| line.contains(mark))
}

fn clang(line: &str, lines: &mut Input<'_>) -> Option<Remark> {
    // A loop that was asked to be vectorized and was not is a warning.
    let (place, mut last) = line
        .split_once(": remark:")
        .or_else(|| line.split_once(": warning: ").filter(|(_, rest)| rest.contains("[-Wpass-failed=")))?;
    // clang-cl writes `FILE(LINE,COL)`, older ones with a space after it.
    let (file, row, column) = match place.trim_end().strip_suffix(')') {
        Some(open) => {
            let (file, at) = open.rsplit_once('(')?;
            let (row, column) = at.split_once(',')?;
            (file, row, column)
        }
        None => {
            let (place, column) = place.rsplit_once(':')?;
            let (file, row) = place.rsplit_once(':')?;
            (file, row, column)
        }
    };
    let (row, column) = (row.parse().ok()?, column.parse().ok()?);
    let mut message = String::new();
    loop {
        if let Some((text, kind, pass)) = flag(last) {
            message.push_str(text);
            return Some(text_remark(pass, kind, file, row, column, &message));
        }
        message.push_str(last);
        message.push('\n');
        last = lines.next_if(|l| !starts_a_diagnostic(l))?;
    }
}

fn indent(line: &str) -> usize {
    line.len() - line.trim_start_matches(' ').len()
}

/// Whether a line can belong to the YAML document that is being read, so that a cut one ends at other output.
fn in_document(line: &str) -> bool {
    line.is_empty()
        || line.starts_with(' ')
        || ["Pass:", "Name:", "DebugLoc:", "Function:", "Hotness:", "Args:"].iter().any(|key| line.starts_with(key))
}

fn yaml(tag: &str, lines: &mut Input<'_>) -> Option<Remark> {
    let kind = match tag.trim_end() {
        "Passed" => RemarkKind::Passed,
        "Missed" | "Failure" => RemarkKind::Missed,
        tag if tag.starts_with("Analysis") => RemarkKind::Analysis,
        _ => return None,
    };
    let mut remark = Remark {
        pass: String::new(),
        kind,
        file: String::new(),
        line: 0,
        column: 0,
        function: None,
        message: String::new(),
    };
    while let Some(line) = lines.next_if(|l| in_document(l)) {
        let entry = line.trim_start();
        let argument = entry.strip_prefix("- ");
        let entry = argument.unwrap_or(entry).trim_start();
        let Some((key, value)) = entry.split_once(':') else { continue };
        let value = value.trim_start();
        let top = !line.starts_with(' ');
        if key == "DebugLoc" {
            let fields = flow(value, lines);
            // The places of the arguments are not the place of the remark.
            if top {
                place(&mut remark, &fields);
            }
            continue;
        }
        let value = scalar(value, line.len() - entry.len(), lines);
        if argument.is_some() {
            remark.message.push_str(&value);
        } else if top && key == "Pass" {
            remark.pass = value;
        } else if top && key == "Function" {
            remark.function = Some(value).filter(|name| !name.is_empty());
        }
    }
    remark.message = remark.message.trim().to_owned();
    (!remark.pass.is_empty()).then_some(remark)
}

/// A value that starts after `key:`, with the further lines that are part of it. `column` is that of the key.
fn scalar(value: &str, column: usize, lines: &mut Input<'_>) -> String {
    if let Some(body) = value.strip_prefix('\'') {
        return quoted(body, '\'', lines);
    }
    if let Some(body) = value.strip_prefix('"') {
        return quoted(body, '"', lines);
    }
    if value.starts_with(['|', '>']) {
        return block(value.starts_with('>'), column, lines);
    }
    let mut text = value.trim_end().to_owned();
    if !text.is_empty() {
        while let Some(more) = lines.next_if(|l| indent(l) > column) {
            text.push(' ');
            text.push_str(more.trim());
        }
    }
    text
}

fn block(folded: bool, column: usize, lines: &mut Input<'_>) -> String {
    let mut text = String::new();
    let mut margin = None;
    while let Some(line) = lines.next_if(|l| l.trim().is_empty() || indent(l) > column) {
        let own = indent(line);
        if margin.is_none() && !line.trim().is_empty() {
            margin = Some(own);
        }
        text.push_str(line.get(own.min(margin.unwrap_or(own))..).unwrap_or_default());
        text.push(if folded { ' ' } else { '\n' });
    }
    let end = text.trim_end().len();
    text.truncate(end);
    text
}

/// A quoted value after its opening quote. A line break in it is a space, an empty line a line break.
fn quoted(first: &str, quote: char, lines: &mut Input<'_>) -> String {
    let mut text = String::new();
    let mut part = first;
    loop {
        let mut chars = part.chars().peekable();
        let mut joined = false;
        let mut solid = text.len();
        while let Some(c) = chars.next() {
            if c == quote {
                if quote != '\'' || chars.next_if_eq(&'\'').is_none() {
                    return text;
                }
                text.push('\'');
            } else if c == '\\' && quote == '"' {
                match chars.next() {
                    Some(code) => text.push(escaped(code, &mut chars)),
                    None => joined = true,
                }
            } else {
                text.push(c);
                if matches!(c, ' ' | '\t') {
                    continue;
                }
            }
            solid = text.len();
        }
        let Some(mut next) = lines.next_if(|l| in_document(l)) else { return text };
        if !joined {
            text.truncate(solid);
        }
        let mut empty = false;
        while next.trim().is_empty() {
            empty = true;
            text.push('\n');
            let Some(line) = lines.next_if(|l| in_document(l)) else { return text };
            next = line;
        }
        if !empty && !joined {
            text.push(' ');
        }
        part = next.trim_start();
    }
}

fn escaped(code: char, rest: &mut impl Iterator<Item = char>) -> char {
    let digits = match code {
        'n' => return '\n',
        't' => return '\t',
        'r' => return '\r',
        '0' => return '\0',
        'x' => 2,
        'u' => 4,
        'U' => 8,
        other => return other,
    };
    let value = rest.take(digits).fold(0_u32, |v, c| v.wrapping_mul(16).wrapping_add(c.to_digit(16).unwrap_or(0)));
    char::from_u32(value).unwrap_or(char::REPLACEMENT_CHARACTER)
}

/// The `key: value` fields of `{ ... }`, which LLVM breaks into several lines when it is long.
fn flow(value: &str, lines: &mut Input<'_>) -> Vec<String> {
    let mut fields = Vec::new();
    let Some(mut part) = value.strip_prefix('{') else { return fields };
    let mut field = String::new();
    let mut quote = None;
    let mut escape = false;
    loop {
        for c in part.chars() {
            if let Some(open) = quote {
                if escape {
                    escape = false;
                } else if c == '\\' && open == '"' {
                    escape = true;
                } else if c == open {
                    quote = None;
                }
            } else if c == ',' {
                fields.push(std::mem::take(&mut field));
                continue;
            } else if c == '}' {
                fields.push(field);
                return fields;
            } else if matches!(c, '\'' | '"') {
                // A quote opens a value, or is the second of a doubled one.
                let before = field.trim_end();
                if before.ends_with(':') || before.ends_with(c) {
                    quote = Some(c);
                }
            }
            field.push(c);
        }
        let Some(next) = lines.next_if(|l| in_document(l)) else {
            fields.push(field);
            return fields;
        };
        field.push(' ');
        part = next.trim_start();
    }
}

fn place(remark: &mut Remark, fields: &[String]) {
    for (key, value) in fields.iter().filter_map(|field| field.split_once(':')) {
        let value = scalar(value.trim(), 0, &mut "".lines().peekable());
        match key.trim() {
            "File" => remark.file = known_file(&value),
            "Line" => remark.line = value.parse().unwrap_or(0),
            "Column" => remark.column = value.parse().unwrap_or(0),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn remark(pass: &str, kind: RemarkKind, at: (&str, u32, u32), function: Option<&str>, message: &str) -> Remark {
        Remark {
            pass: pass.to_owned(),
            kind,
            file: at.0.to_owned(),
            line: at.1,
            column: at.2,
            function: function.map(str::to_owned),
            message: message.to_owned(),
        }
    }

    #[test]
    fn rustc_notes() {
        let text = "warning: unused variable\n  --> a.rs:1:1\n\n\
            note: C:\\a b\\x.rs:475:0 inline (success): 'f' inlined into 'kernel' with (cost=-35) \
            at callsite g:1:0;\n\n\
            note: <unknown file>:0:0 sdagisel (missed): FastISel missed call: x: y (in function: _R7)\n\n\
            note: a.rs:2:1 stack-frame-layout (analysis): \n      Function: kernel\n\
            \x20     Offset: [SP-8], Type: Spill\n\n\
            note: a.rs:2:0 size-info (analysis): Delta: 2\n\n\
            note: a.rs:2:0 prologepilog (analysis): 136 stack bytes in function 'kernel'\n\n\
            note: this is no remark\n";
        assert_eq!(
            parse(text),
            [
                remark(
                    "inline",
                    RemarkKind::Passed,
                    ("C:\\a b\\x.rs", 475, 0),
                    Some("kernel"),
                    "'f' inlined into 'kernel' with (cost=-35) at callsite g:1:0;",
                ),
                remark(
                    "sdagisel",
                    RemarkKind::Missed,
                    ("", 0, 0),
                    Some("_R7"),
                    "FastISel missed call: x: y (in function: _R7)",
                ),
                remark(
                    "stack-frame-layout",
                    RemarkKind::Analysis,
                    ("a.rs", 2, 1),
                    Some("kernel"),
                    "Function: kernel\nOffset: [SP-8], Type: Spill",
                ),
            ]
        );
    }

    #[test]
    fn clang_remarks_skip_the_source_excerpts() {
        let text = "C:\\s.c:8:1: remark: vectorized loop (width: 8) [-Rpass=loop-vectorize]\n\
            \x20   8 |     for (;;) {\n\x20     | ^\n\
            s.c:6:5: remark: BasicBlock: \nJCC_1: 1\n [-Rpass-analysis=asm-printer]\n\
            s.c:6:1: remark: \nFunction: total\nOffset: [SP-24], Type: Spill [-Rpass-analysis=stack-frame-layout]\n\
            s.c:6:5: note: could not determine the original source location for s.c:0:0\n\
            s.c:3:2: warning: loop not vectorized [-Wpass-failed=transform-warning]\n\
            s.c:4:2: remark: cut off\n\
            s.c:5:2: remark: 'a' not inlined into 'b' because no [-Rpass-missed=inline]\n";
        assert_eq!(
            parse(text),
            [
                remark("loop-vectorize", RemarkKind::Passed, ("C:\\s.c", 8, 1), None, "vectorized loop (width: 8)"),
                remark(
                    "stack-frame-layout",
                    RemarkKind::Analysis,
                    ("s.c", 6, 1),
                    Some("total"),
                    "Function: total\nOffset: [SP-24], Type: Spill",
                ),
                remark("transform-warning", RemarkKind::Missed, ("s.c", 3, 2), None, "loop not vectorized"),
                remark("inline", RemarkKind::Missed, ("s.c", 5, 2), Some("b"), "'a' not inlined into 'b' because no"),
            ]
        );
    }

    #[test]
    fn clang_cl_writes_the_place_in_parentheses() {
        let text = "C:\\a (x86)\\s.c(8,3): remark: vectorized loop [-Rpass=loop-vectorize]\n\
            s.c(9,1) : remark: unrolled [-Rpass=loop-unroll]\n";
        assert_eq!(
            parse(text),
            [
                remark("loop-vectorize", RemarkKind::Passed, ("C:\\a (x86)\\s.c", 8, 3), None, "vectorized loop"),
                remark("loop-unroll", RemarkKind::Passed, ("s.c", 9, 1), None, "unrolled"),
            ]
        );
    }

    #[test]
    fn yaml_documents() {
        let text = "--- !Passed\nPass:            inline\nName:            Inlined\n\
            DebugLoc:        { File: 'a, it''s.c', Line: 9, \n                   Column: 4 }\n\
            Function:        total\nArgs:\n  - String:          ''''\n  - Callee:          twice\n\
            \x20   DebugLoc:        { File: 'b.c', Line: 3, Column: 0 }\n\
            \x20 - String:          ''' inlined into '''\n  - Caller:          total\n  - String:          \"'\\n\"\n\
            \x20 - String:          'folded\n      over lines'\n...\n\
            --- !AnalysisAliasing\nPass:            loop-vectorize\nArgs:\n  - String:          |\n\
            \x20       one\n        two\n...\n\
            --- !Analysis\nPass:            asm-printer\nArgs:\n  - String:          'BasicBlock: '\n...\n";
        assert_eq!(
            parse(text),
            [
                remark(
                    "inline",
                    RemarkKind::Passed,
                    ("a, it's.c", 9, 4),
                    Some("total"),
                    "'twice' inlined into 'total'\nfolded over lines",
                ),
                remark("loop-vectorize", RemarkKind::Analysis, ("", 0, 0), None, "one\ntwo"),
            ]
        );
    }

    #[test]
    fn damaged_input() {
        for text in [
            "",
            "note: ",
            "note: a.rs:99999999999:0 inline (success): x",
            "note: ::::::1:2 ",
            ":1:1: remark:",
            "--- !Passed",
            "--- !Unknown\nPass: inline",
            "a:b:c: remark: x [-Rpass=y]",
        ] {
            assert_eq!(parse(text), [], "{text:?}");
        }
        let cut = "--- !Missed\nPass: gvn\nDebugLoc: { File: 'a\nArgs:\n  - String: \"\\x\n\
            a.c:1:1: remark: next [-Rpass=licm]\n";
        let passes: Vec<String> = parse(cut).into_iter().map(|r| r.pass).collect();
        assert_eq!(passes, ["gvn", "licm"]);
    }
}
