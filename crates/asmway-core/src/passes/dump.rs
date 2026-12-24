//! Takes the output of `-print-changed=quiet` apart.

use std::borrow::Cow;

/// The function after a pass that changed it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    /// `LoopVectorizePass`, or for a machine pass its short name, `greedy`.
    pub pass: String,
    /// The code of the function, or empty when the pass deleted it.
    pub code: String,
}

/// The steps of the function with this raw name, in the order they ran. Other output of the compiler is skipped.
#[must_use]
pub fn steps(text: &str, function: &str) -> Vec<Step> {
    let mut steps = Vec::new();
    let mut header = None;
    let mut body = Vec::new();
    for line in text.lines() {
        if let Some(next) = header_of(line) {
            take(&mut steps, header.replace(next), &body, function);
            body.clear();
        } else if header.is_some() {
            body.push(line);
        }
    }
    take(&mut steps, header, &body, function);
    steps
}

/// What stands between `***` and `***`. Machine passes can put `#` before it and `:` after it.
fn header_of(line: &str) -> Option<&str> {
    let line = line.strip_prefix("# ").unwrap_or(line).trim_end();
    let line = line.strip_suffix(':').unwrap_or(line);
    let inner = line.strip_prefix("*** ")?.strip_suffix(" ***")?;
    inner.starts_with("IR ").then_some(inner)
}

/// Adds the step that one header and the text under it stand for, when it is one of this function.
fn take(steps: &mut Vec<Step>, header: Option<&str>, body: &[&str], function: &str) {
    let Some(header) = header else { return };
    let (rest, deleted) = if let Some(rest) = header.strip_prefix("IR Dump After ") {
        (rest, false)
    } else if let Some(rest) = header.strip_prefix("IR Deleted After ") {
        (rest, true)
    } else {
        return;
    };
    // Without a target there is no telling which function it was.
    let Some((pass, target)) = rest.rsplit_once(" on ") else { return };
    let in_loop = target.strip_prefix("loop ");
    let ours = if target == "[module]" {
        // A module pass deletes things of a module, which need not be this function.
        !deleted
    } else if let Some(list) = target.strip_prefix('(').and_then(|t| t.strip_suffix(')')) {
        list.split(", ").any(|name| name == function)
    } else if let Some(in_loop) = in_loop {
        // A deleted loop leaves the function there.
        !deleted && in_loop.rsplit_once(" in function ").is_some_and(|(_, name)| name == function)
    } else {
        target == function
    };
    if !ours {
        return;
    }
    let code = if deleted {
        String::new()
    } else {
        // A dump of a loop alone has no function to cut out, so it is left out here.
        match cut_machine(body, function).or_else(|| cut_ir(body, function)) {
            Some(code) => code,
            None => return,
        }
    };
    // A module or a call graph is printed when anything in it changed.
    if steps.last().is_some_and(|last: &Step| last.code == code) {
        return;
    }
    steps.push(Step { pass: short(pass).to_owned(), code });
}

/// `Machine code sinking (machine-sink)` is `machine-sink`.
fn short(pass: &str) -> &str {
    pass.strip_suffix(')').and_then(|p| p.rsplit_once('(')).map_or(pass, |(_, name)| name)
}

fn cut_machine(body: &[&str], function: &str) -> Option<String> {
    let start = body.iter().position(|line| {
        let name = line.strip_prefix("# Machine code for function ");
        name.and_then(|rest| rest.strip_prefix(function)).is_some_and(|rest| rest.starts_with(':'))
    })?;
    Some(up_to(body.get(start..)?, |line| line.starts_with("# End machine code for function ")))
}

fn cut_ir(body: &[&str], function: &str) -> Option<String> {
    let start = body.iter().position(|line| defines(line, function))?;
    Some(up_to(body.get(start..)?, |line| line.trim_end() == "}"))
}

/// The lines up to and with the first that ends the function, or all of them when the text breaks off.
fn up_to(lines: &[&str], last: impl Fn(&str) -> bool) -> String {
    let mut code = String::new();
    for line in lines {
        code.push_str(line);
        code.push('\n');
        if last(line) {
            break;
        }
    }
    code
}

/// Whether the line is the `define` of the function.
fn defines(line: &str, function: &str) -> bool {
    defined(line).is_some_and(|name| name == function)
}

/// The name of the function that the line is the `define` of, as headers and machine code write it: without quotes and
/// escapes.
pub(super) fn defined(line: &str) -> Option<Cow<'_, str>> {
    let rest = line.strip_prefix("define ")?;
    // The name of a type before it can be quoted and hold an `@`.
    let mut quoted = false;
    let at = rest.bytes().position(|byte| {
        quoted ^= byte == b'"';
        !quoted && byte == b'@'
    });
    let name = rest.get(at?.checked_add(1)?..)?;
    match name.strip_prefix('"') {
        Some(name) => name.split_once('"').map(|(name, _)| {
            if name.contains('\\') {
                Cow::Owned(String::from_utf8_lossy(&unescape(name)).into_owned())
            } else {
                Cow::Borrowed(name)
            }
        }),
        None => name.split_once('(').map(|(name, _)| Cow::Borrowed(name)),
    }
}

/// The bytes of a quoted name: `\\` is a backslash, and `\` with two hex digits is that byte.
fn unescape(name: &str) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(name.len());
    let mut rest = name.as_bytes();
    while let Some((&first, tail)) = rest.split_first() {
        rest = tail;
        let byte = match (first, tail) {
            (b'\\', [b'\\', after @ ..]) => {
                rest = after;
                b'\\'
            }
            (b'\\', [high, low, after @ ..]) => match (hex(*high), hex(*low)) {
                (Some(high), Some(low)) => {
                    rest = after;
                    high * 16 + low
                }
                _ => first,
            },
            _ => first,
        };
        bytes.push(byte);
    }
    bytes
}

fn hex(digit: u8) -> Option<u8> {
    char::from(digit).to_digit(16).and_then(|d| u8::try_from(d).ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn step(pass: &str, code: &str) -> Step {
        Step { pass: pass.to_owned(), code: code.to_owned() }
    }

    #[test]
    fn function_module_and_call_graph() {
        let text = "warning: something\n\
            *** IR Dump After SROAPass on f ***\n; Function Attrs: nounwind\ndefine i32 @f() {\n  ret i32 1\n}\n\
            *** IR Dump After SROAPass on g ***\ndefine i32 @g() {\n  ret i32 9\n}\n\
            *** IR Dump After GlobalOptPass on [module] ***\n\
            define i32 @g() {\n  ret i32 9\n}\ndefine i32 @f() {\n  ret i32 2\n}\n!0 = !{}\n\
            *** IR Dump After InlinerPass on (f) ***\ndefine i32 @f() {\n  ret i32 2\n}\n\
            *** IR Dump After InlinerPass on (g, f) ***\r\ndefine i32 @f() {\r\n  ret i32 3\r\n}\r\n";
        assert_eq!(
            steps(text, "f"),
            [
                step("SROAPass", "define i32 @f() {\n  ret i32 1\n}\n"),
                step("GlobalOptPass", "define i32 @f() {\n  ret i32 2\n}\n"),
                step("InlinerPass", "define i32 @f() {\n  ret i32 3\n}\n"),
            ]
        );
    }

    #[test]
    fn a_loop_alone_is_left_out_and_a_whole_function_is_not() {
        let text = "*** IR Dump After LoopRotatePass on loop %<unnamed loop> in function f ***\n\n\
            ; Preheader:\n4:\n  br label %9\n\
            *** IR Dump After LICMPass on loop %a in function f ***\ndefine void @f() {\n}\n";
        assert_eq!(steps(text, "f"), [step("LICMPass", "define void @f() {\n}\n")]);
    }

    #[test]
    fn machine_code_and_deletion() {
        let text = "# *** IR Dump After Greedy Register Allocator (greedy) on f ***:\n\
            # Machine code for function f: NoPHIs\nbb.0:\n  RET 0\n\n# End machine code for function f.\n\nnoise\n\
            *** IR Deleted After LoopDeletionPass on loop %x in function f ***\n\
            *** IR Deleted After LoopDeletionPass ***\n\
            *** IR Deleted After InlinerPass on (f) ***\n";
        let code = "# Machine code for function f: NoPHIs\nbb.0:\n  RET 0\n\n# End machine code for function f.\n";
        assert_eq!(steps(text, "f"), [step("greedy", code), step("InlinerPass", "")]);
    }

    #[test]
    fn quoted_names() {
        assert!(defines(r#"define %"a@b" @"x\20y\\z"(i32 %0) {"#, r"x y\z"));
        assert!(defines("define void @?f@@YAXXZ() {", "?f@@YAXXZ"));
        assert!(!defines("define void @ff() {", "f"));
        assert!(!defines(r#"define void @"f\"#, "f"));
        assert_eq!(unescape(r"a\zz\4"), br"a\zz\4");
    }

    #[test]
    fn damaged_text() {
        assert_eq!(steps("", "f"), []);
        assert_eq!(steps("*** IR Dump After X ***\n*** IR Dump After on ***\n*** ***\n***", "f"), []);
        let cut_off = "*** IR Dump After X on f ***\ndefine void @f() {\n  br";
        assert_eq!(steps(cut_off, "f"), [step("X", "define void @f() {\n  br\n")]);
    }
}
