//! What symbol names say.

use std::fmt::Write;

use crate::model::CheckKind;
use rustc_demangle::try_demangle;

/// Generic arguments nest a few deep in real names. A damaged one must not make rewriting it quadratic.
const MAX_DEPTH: usize = 64;

/// Longer names stay as they are: demangling takes time and memory in proportion to the text it writes, and a damaged
/// name can write much more than it is long.
const MAX_ITANIUM: usize = 4096;

const GLOBAL: &str = "alloc::alloc::Global";

/// Up to three of the names that `text` could be meant as, the closest first. Only the last part of a path counts.
#[must_use]
pub fn similar<'a>(text: &str, names: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let last = |name: &str| {
        let plain = name.split_once('<').map_or(name, |(before, _)| if before.is_empty() { name } else { before });
        let plain = plain.trim_end_matches(':');
        plain.rsplit("::").next().unwrap_or(plain).to_lowercase().chars().collect::<Vec<char>>()
    };
    let wanted = last(text);
    let limit = (wanted.len() / 3).clamp(1, 3);
    let mut found: Vec<(usize, &str)> = Vec::new();
    for name in names {
        let part = last(name);
        if part.len().abs_diff(wanted.len()) <= limit {
            let distance = distance(&wanted, &part);
            if distance <= limit && distance < wanted.len() {
                found.push((distance, name));
            }
        }
    }
    found.sort_unstable();
    found.dedup();
    found.into_iter().take(3).map(|(_, name)| name.to_owned()).collect()
}

/// How many letters have to be put in, taken out, changed or swapped with the next one.
fn distance(one: &[char], other: &[char]) -> usize {
    let of = |list: &[usize], at: usize| list.get(at).copied().unwrap_or(usize::MAX - 1);
    let mut before = Vec::new();
    let mut above: Vec<usize> = (0..=other.len()).collect();
    let mut previous = None;
    for (row, letter) in (1..).zip(one) {
        let mut here = vec![row];
        for (at, against) in other.iter().enumerate() {
            let changed = of(&above, at) + usize::from(letter != against);
            let mut least = changed.min(of(&above, at + 1) + 1).min(of(&here, at) + 1);
            if at > 0 && previous == Some(against) && other.get(at - 1) == Some(letter) {
                least = least.min(of(&before, at - 1) + 1);
            }
            here.push(least);
        }
        before = std::mem::replace(&mut above, here);
        previous = Some(letter);
    }
    of(&above, other.len())
}

/// For people: demangled, without hashes. Rust names from a PDB are shown as Rust writes them.
/// C++ names are shown as C++ writes them.
#[must_use]
pub fn display(raw: &str) -> String {
    // LLVM adds it to a private name that another unit of the same crate uses.
    let raw = match raw.rsplit_once(".llvm.") {
        Some((head, hash)) if !hash.is_empty() && hash.bytes().all(|b| b.is_ascii_hexdigit() || b == b'@') => head,
        _ => raw,
    };
    // Most names are not longer for people, and the parts of one come in small pieces.
    let mut text = String::with_capacity(raw.len());
    match try_demangle(raw) {
        Ok(name) => {
            // A `String` takes all of it.
            let _ = write!(text, "{name:#}{}", raw.get(name.as_str().len()..).unwrap_or_default());
        }
        Err(_) => {
            if let Some(shown) = itanium(raw) {
                return shown;
            }
            let style = Style { display: true, demangled: false, fold: false };
            let rewritten = if has_rust_forms(raw) { rewrite(raw, style) } else { None };
            text.push_str(rewritten.as_deref().unwrap_or(raw));
        }
    }
    text
}

/// A C++ name of the Itanium form (`_Z`), as C++ writes it. What follows the name stays: a compiler suffix such as
/// `.cold` and an ELF version such as `@GLIBC_2.2.5`. `None` for any other name, and for one too long to read.
fn itanium(raw: &str) -> Option<String> {
    // Checked before any parsing: display is called for every name of a file.
    if !raw.starts_with("_Z") || raw.len() > MAX_ITANIUM {
        return None;
    }
    let versioned = raw.split_once('@').map_or(raw, |(head, _)| head);
    let mangled = without_suffixes(versioned);
    let symbol = cpp_demangle::Symbol::new(mangled).ok()?;
    let mut shown = Bounded(String::new());
    symbol.structured_demangle(&mut shown, &cpp_demangle::DemangleOptions::new()).ok()?;
    let rest = raw.get(mangled.len()..)?;
    Some(format!("{}{rest}", shown.0))
}

/// Stops the demangler once its text passes `MAX_ITANIUM`: a damaged name can make it write one part again and again.
struct Bounded(String);

impl std::fmt::Write for Bounded {
    fn write_str(&mut self, text: &str) -> std::fmt::Result {
        if self.0.len() + text.len() > MAX_ITANIUM {
            return Err(std::fmt::Error);
        }
        self.0.push_str(text);
        Ok(())
    }
}

/// The same for the same function in two builds.
#[must_use]
pub fn key(raw: &str) -> String {
    // MSVC C++ names start with `?` and have no compiler suffixes to take off.
    if raw.starts_with('?') {
        return raw.to_owned();
    }
    let name = without_suffixes(raw);
    match try_demangle(name) {
        Ok(name) => {
            let text = format!("{name:#}");
            rewrite(&text, Style { display: false, demangled: true, fold: true }).unwrap_or(text)
        }
        Err(_) if name.contains(['<', '$']) => {
            let fold = is_surely_rust(name);
            rewrite(name, Style { display: false, demangled: false, fold }).unwrap_or_else(|| name.to_owned())
        }
        Err(_) => name.to_owned(),
    }
}

/// `Some` when the function never returns.
#[must_use]
pub fn check_kind(raw: &str) -> Option<CheckKind> {
    if raw.starts_with('?') {
        return raw.starts_with("?terminate@@").then_some(CheckKind::Other);
    }
    let name = without_suffixes(raw);
    let name = name.strip_prefix("__imp_").unwrap_or(name);
    // ELF symbol versions: `abort@GLIBC_2.2.5`.
    let name = name.split_once('@').map_or(name, |(head, _)| head);
    if is_c_exit(name) {
        return Some(CheckKind::Other);
    }
    if let Some(rest) = name.strip_prefix("_ZSt") {
        return itanium_std_kind(rest);
    }
    if name.starts_with("_R") || name.starts_with("_ZN") {
        // Most calls go elsewhere, and demangling allocates.
        if !["4core", "5alloc", "3std", "7___rustc"].iter().any(|c| name.contains(c)) {
            return None;
        }
        let path = format!("{:#}", try_demangle(name).ok()?);
        path_kind(&path)
    } else if name.contains("::") {
        path_kind(name)
    } else {
        None
    }
}

fn without_suffixes(mut name: &str) -> &str {
    loop {
        let Some((head, last)) = name.rsplit_once('.') else { return name };
        if last == "cold" && !head.is_empty() {
            name = head;
            continue;
        }
        let Some((rest, marker)) = head.rsplit_once('.') else { return name };
        let numbered = match marker {
            "llvm" => last.bytes().all(|b| b.is_ascii_hexdigit() || b == b'@'),
            "part" | "cold" | "constprop" | "isra" | "lto_priv" => last.bytes().all(|b| b.is_ascii_digit()),
            _ => false,
        };
        if !numbered || last.is_empty() || rest.is_empty() {
            return name;
        }
        name = rest;
    }
}

/// How to write a name again. A PDB spells Rust names the CodeView way (`ref$<str$>`, `closure$0`), symbols the Rust
/// way (`&str`, `{closure#0}`); a key has to be one text for both.
#[derive(Clone, Copy)]
struct Style {
    /// For people, else for a key.
    display: bool,
    /// The text came from a symbol, else from debug information.
    demangled: bool,
    /// Move all generic arguments of a path to its end. The two spellings put them on different parts of it: a symbol
    /// writes `<T<u32>>::f`, a PDB `T<u32>::f<u32>` or `T::f<u32>`. Also leaves out the default allocator.
    fold: bool,
}

impl Style {
    fn comma(self) -> &'static str {
        if self.display { ", " } else { "," }
    }

    fn semicolon(self) -> &'static str {
        if self.display { "; " } else { ";" }
    }

    fn equals(self) -> &'static str {
        if self.display { " = " } else { "=" }
    }
}

/// A path or type, with the generic arguments that wait for its end.
#[derive(Default)]
struct Item {
    path: String,
    args: Vec<String>,
}

impl Item {
    fn is_empty(&self) -> bool {
        self.path.is_empty() && self.args.is_empty()
    }

    fn flush(&mut self, style: Style) {
        if !self.args.is_empty() {
            self.path.push('<');
            self.path.push_str(&self.args.join(style.comma()));
            self.path.push('>');
            self.args.clear();
        }
    }

    fn text(mut self, style: Style) -> String {
        self.flush(style);
        self.path
    }
}

/// What is between a bracket and its end, or the whole name.
#[derive(Default)]
struct Group {
    open: char,
    /// `<T>` or `<T as Trait>`, not generic arguments.
    qualified: bool,
    done: Vec<Item>,
    current: Item,
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '$'
}

/// A word of a path, the CodeView names of unnamed things turned into the Rust ones.
fn word_text(word: &str, style: Style) -> String {
    match word {
        "str$" => return "str".to_owned(),
        "never$" => return "!".to_owned(),
        _ => {}
    }
    if let Some((label, number)) = word.split_once('$')
        && !number.is_empty()
        && number.bytes().all(|b| b.is_ascii_digit())
    {
        let base = label.strip_suffix("_env").unwrap_or(label);
        let coroutine = matches!(
            base,
            "closure"
                | "async_fn"
                | "async_block"
                | "async_closure"
                | "async_gen_fn"
                | "async_gen_block"
                | "async_gen_closure"
                | "gen_fn"
                | "gen_block"
                | "gen_closure"
                | "coroutine"
        );
        if coroutine {
            // Symbols call every kind of these a closure.
            let shown = if style.display { base } else { "closure" };
            return format!("{{{shown}#{number}}}");
        }
        if label == "constant" {
            return format!("{{constant#{number}}}");
        }
    }
    word.to_owned()
}

/// Has a spelling that only rustc's CodeView names have.
fn has_rust_forms(name: &str) -> bool {
    let forms = [
        "enum2$<",
        "ref$<",
        "ref_mut$<",
        "ptr_const$<",
        "ptr_mut$<",
        "slice2$<",
        "array$<",
        "tuple$<",
        "dyn$<",
        "str$",
        "never$",
        "impl$",
    ];
    let style = Style { display: true, demangled: false, fold: false };
    forms.iter().any(|form| name.contains(form))
        || name.split(|c| !is_word(c)).any(|word| word.contains('$') && word_text(word, style) != word)
}

/// A C++ name must not have its generic arguments moved: it can have both `T<int>::f` and `T<int>::f<int>`.
fn is_surely_rust(name: &str) -> bool {
    let without_pointers = name.replace("(*)", "");
    if without_pointers.contains(['`', '&', '*']) || name.contains("operator") {
        return false;
    }
    has_rust_forms(name)
        || name.contains("core::")
        || name.contains("alloc::")
        || name.split(|c| !is_word(c)).any(|word| {
            matches!(
                word,
                "u8" | "u16"
                    | "u32"
                    | "u64"
                    | "u128"
                    | "usize"
                    | "i8"
                    | "i16"
                    | "i32"
                    | "i64"
                    | "i128"
                    | "isize"
                    | "f32"
                    | "f64"
            )
        })
}

/// `None` when the brackets do not match, as in `operator<`. No recursion: the input decides the depth.
fn rewrite(name: &str, style: Style) -> Option<String> {
    let mut outer: Vec<Group> = Vec::new();
    let mut group = Group::default();
    let mut rest = name;
    while let Some(c) = rest.chars().next() {
        if is_word(c) {
            let end = rest.find(|c| !is_word(c)).unwrap_or(rest.len());
            let (word, after) = rest.split_at_checked(end)?;
            group.current.path.push_str(&word_text(word, style));
            rest = after;
            continue;
        }
        rest = rest.get(c.len_utf8()..)?;
        match c {
            '<' | '(' | '[' => {
                let mut qualified = false;
                if c == '<' {
                    let path = &mut group.current.path;
                    if style.demangled && path.ends_with("::") {
                        path.truncate(path.len().saturating_sub(2));
                    } else {
                        qualified = path.is_empty() || path.ends_with([' ', '&', ':']);
                    }
                } else {
                    group.current.flush(style);
                }
                if outer.len() >= MAX_DEPTH {
                    return None;
                }
                let inner = Group { open: c, qualified, ..Group::default() };
                outer.push(std::mem::replace(&mut group, inner));
            }
            '>' | ')' | ']' => {
                let parent = outer.pop()?;
                let closed = std::mem::replace(&mut group, parent);
                if !matches!((closed.open, c), ('<', '>') | ('(', ')') | ('[', ']')) {
                    return None;
                }
                close(&mut group, closed, rest, style);
            }
            ',' => {
                group.done.push(std::mem::take(&mut group.current));
            }
            // The arrow of a function type closes nothing.
            '-' if rest.starts_with('>') => {
                group.current.flush(style);
                group.current.path.push_str("->");
                rest = rest.get(1..)?;
            }
            ' ' => {
                let next = rest.trim_start().chars().next();
                let path = &group.current.path;
                let before_mark = matches!(next, Some('>' | ',' | ')' | ']' | '=' | ';'));
                if before_mark || path.is_empty() || path.ends_with([' ', '=', ';']) {
                    continue;
                }
                group.current.flush(style);
                group.current.path.push(' ');
            }
            ':' | '{' | '}' | '#' => group.current.path.push(c),
            _ => {
                group.current.flush(style);
                match c {
                    ';' => group.current.path.push_str(style.semicolon()),
                    '=' => group.current.path.push_str(style.equals()),
                    _ => group.current.path.push(c),
                }
            }
        }
    }
    (outer.is_empty() && group.done.is_empty()).then(|| group.current.text(style))
}

/// Puts a group that has ended into the one around it. `rest` is what follows in the name.
fn close(parent: &mut Group, closed: Group, rest: &str, style: Style) {
    let Group { open, qualified, done: mut items, current } = closed;
    let trailing_comma = current.is_empty() && !items.is_empty();
    items.push(current);
    items.retain(|item| !item.is_empty());
    match open {
        '<' if qualified => {
            // `<a::T<u32>>::f` is `a::T<u32>::f`. Other types keep the brackets: a PDB names their impl by a number.
            let named = |item: &Item| {
                item.path.starts_with(|c: char| c.is_alphabetic() || c == '_')
                    && item.path.contains("::")
                    && !item.path.contains(' ')
            };
            if style.demangled
                && !style.display
                && parent.current.is_empty()
                && rest.starts_with("::")
                && items.len() == 1
                && items.first().is_some_and(named)
                && let Some(item) = items.pop()
            {
                parent.current = item;
            } else {
                let inner = texts(items, style).join(style.comma());
                parent.current.path.push('<');
                parent.current.path.push_str(&inner);
                parent.current.path.push('>');
            }
        }
        '<' => close_arguments(parent, items, style),
        '(' => {
            let count = items.len();
            let mut inner = texts(items, style).join(style.comma());
            if trailing_comma && count == 1 {
                inner.push(',');
            }
            let path = &mut parent.current.path;
            // `u8 (*)(u16)` is `fn(u16) -> u8`.
            if (style.fold || style.display)
                && let Some(result) = path.strip_suffix("(*)")
            {
                let result = result.trim_end();
                *path = if result == "void" { format!("fn({inner})") } else { format!("fn({inner}) -> {result}") };
            } else {
                path.push('(');
                path.push_str(&inner);
                path.push(')');
            }
        }
        _ => {
            let inner = texts(items, style).join(style.comma());
            parent.current.path.push('[');
            parent.current.path.push_str(&inner);
            parent.current.path.push(']');
        }
    }
}

fn texts(items: Vec<Item>, style: Style) -> Vec<String> {
    items.into_iter().map(|item| item.text(style)).collect()
}

fn close_arguments(parent: &mut Group, mut items: Vec<Item>, style: Style) {
    // `ref$<..>` and the like are types spelled as generics, `impl$<..>` stays as it is.
    if parent.current.path.ends_with('$') {
        let label = std::mem::take(&mut parent.current.path);
        if label == "enum2$"
            && items.len() == 1
            && let Some(item) = items.pop()
        {
            parent.current = item;
            return;
        }
        let inner = texts(items, style);
        parent.current.path =
            type_form(&label, &inner, style).unwrap_or_else(|| format!("{label}<{}>", inner.join(style.comma())));
        return;
    }
    let mut list = texts(items, style);
    if !style.fold {
        let inner = list.join(style.comma());
        parent.current.path.push('<');
        parent.current.path.push_str(&inner);
        parent.current.path.push('>');
        return;
    }
    // Symbols leave the default allocator out. In the first of several places it is no default.
    let len = list.len();
    list = list
        .into_iter()
        .enumerate()
        .filter(|(at, arg)| arg.as_str() != GLOBAL || (*at == 0 && len > 1))
        .map(|(_, arg)| arg)
        .collect();
    // A PDB repeats the arguments of the type on its method.
    let args = &mut parent.current.args;
    if !style.demangled && !args.is_empty() && list.starts_with(args) {
        *args = list;
    } else {
        args.append(&mut list);
    }
}

fn type_form(label: &str, inner: &[String], style: Style) -> Option<String> {
    Some(match (label, inner) {
        ("ref$", [to]) => format!("&{to}"),
        ("ref_mut$", [to]) => format!("&mut {to}"),
        ("ptr_const$", [to]) => format!("*const {to}"),
        ("ptr_mut$", [to]) => format!("*mut {to}"),
        ("slice2$", [of]) => format!("[{of}]"),
        ("array$", [of, len]) => format!("[{of}{}{len}]", style.semicolon()),
        ("tuple$", [one]) => format!("({one},)"),
        ("tuple$", _) => format!("({})", inner.join(style.comma())),
        ("dyn$", [_, ..]) => format!("dyn {}", inner.join(" + ")),
        ("assoc$", [name, to]) => format!("{name}{}{to}", style.equals()),
        _ => return None,
    })
}

fn is_c_exit(name: &str) -> bool {
    matches!(
        name,
        "abort"
            | "exit"
            | "_exit"
            | "_Exit"
            | "quick_exit"
            | "longjmp"
            | "_longjmp"
            | "siglongjmp"
            | "__longjmp_chk"
            | "__stack_chk_fail"
            | "__assert_fail"
            | "__assert_rtn"
            | "_assert"
            | "_wassert"
            | "__cxa_throw"
            | "__cxa_rethrow"
            | "__clang_call_terminate"
            | "_CxxThrowException"
            | "__fastfail"
            | "__report_gsfailure"
            | "__report_securityfailure"
            | "__report_rangecheckfailure"
            | "__raise_securityfailure"
            | "_invoke_watson"
            | "_invalid_parameter_noinfo_noreturn"
    )
}

/// What follows `_ZSt`: the length of a name in `std`, then the name.
fn itanium_std_kind(rest: &str) -> Option<CheckKind> {
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    let (len, rest) = rest.split_at_checked(digits)?;
    let name = rest.get(..len.parse().ok()?)?;
    if name == "terminate" { Some(CheckKind::Other) } else { throw_kind(name) }
}

fn throw_kind(name: &str) -> Option<CheckKind> {
    let what = name.strip_prefix("__throw_")?;
    Some(match what {
        "length_error" | "bad_alloc" => CheckKind::Allocation,
        _ if what.starts_with("out_of_range") => CheckKind::Bounds,
        _ => CheckKind::Other,
    })
}

/// A readable path, from a demangled name or from debug information. Only the standard libraries count.
fn path_kind(path: &str) -> Option<CheckKind> {
    let path = without_generics(path);
    let start = path.trim_start_matches('<');
    // `<[T]>::..`: only the standard library can give a slice methods of its own.
    if !["core::", "alloc::", "std::", "__rustc::", "["].iter().any(|c| start.starts_with(c)) {
        return None;
    }
    let name = path
        .rsplit("::")
        .find(|s| !matches!(*s, "runtime" | "compiletime" | "do_panic" | "rt_panic" | "rt_error" | "ct_error"))?;
    let name = without_generics(name);
    let name = name.strip_suffix("_rt").or_else(|| name.strip_suffix("_ct")).unwrap_or(name);
    Some(match name {
        "panic_bounds_check" => CheckKind::Bounds,
        "slice_index_fail"
        | "slice_start_index_len_fail"
        | "slice_end_index_len_fail"
        | "slice_index_order_fail"
        | "slice_start_index_overflow_fail"
        | "slice_end_index_overflow_fail"
        | "slice_error_fail"
        | "len_mismatch_fail"
        | "split_at_fail"
        | "split_at_mut_fail" => CheckKind::Slice,
        "unwrap_failed" | "expect_failed" => CheckKind::Unwrap,
        "handle_alloc_error" | "capacity_overflow" | "rust_oom" | "__rust_alloc_error_handler" => CheckKind::Allocation,
        "handle_error" if path.contains("raw_vec") => CheckKind::Allocation,
        _ if name.starts_with("panic_const_") => {
            if name.ends_with("_overflow") || name.ends_with("_by_zero") {
                CheckKind::Arithmetic
            } else {
                CheckKind::Other
            }
        }
        "panic"
        | "panic_fmt"
        | "panic_display"
        | "panic_explicit"
        | "panic_str_2015"
        | "unreachable_display"
        | "panic_nounwind"
        | "panic_nounwind_fmt"
        | "panic_nounwind_nobacktrace"
        | "panic_cannot_unwind"
        | "panic_in_cleanup"
        | "panic_misaligned_pointer_dereference"
        | "panic_null_pointer_dereference"
        | "panic_invalid_enum_construction"
        | "panic_already_borrowed"
        | "panic_already_mutably_borrowed"
        | "assert_failed"
        | "assert_failed_inner"
        | "assert_matches_failed"
        | "begin_panic"
        | "begin_panic_handler"
        | "rust_begin_unwind"
        | "panic_handler"
        | "rust_panic_with_hook"
        | "resume_unwind"
        | "abort"
        | "abort_internal"
        | "exit"
        | "terminate" => CheckKind::Other,
        _ => return throw_kind(name),
    })
}

/// Without the generic arguments at the end, `::<u32>` or `<u32>`.
fn without_generics(path: &str) -> &str {
    if !path.ends_with('>') {
        return path;
    }
    let mut depth = 0usize;
    let mut bytes = path.bytes().enumerate().rev().peekable();
    while let Some((at, byte)) = bytes.next() {
        match byte {
            // The arrow of a function type closes nothing.
            b'>' if bytes.peek().is_none_or(|&(_, before)| before != b'-') => depth = depth.saturating_add(1),
            b'<' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return path.get(..at).map_or(path, |head| head.trim_end_matches("::"));
                }
            }
            _ => {}
        }
    }
    path
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOUNDS: &str = "_RNvNtCs8xEFJqa6dYS_4core9panicking18panic_bounds_check";

    #[test]
    fn displays_rust_names_without_hashes() {
        assert_eq!(display(BOUNDS), "core::panicking::panic_bounds_check");
        assert_eq!(display("_ZN3foo3bar17h05af221e174051e9E"), "foo::bar");
        assert_eq!(display("_RNvCs1F21stXub8a_6kernel3mix.cold"), "kernel::mix.cold");
        assert_eq!(display("_RNvCs1F21stXub8a_6kernel3mix.llvm.123"), "kernel::mix");
    }

    #[test]
    fn shows_itanium_names_as_cpp_writes_them() {
        assert_eq!(display("_ZN3foo3barEv"), "foo::bar()");
        assert_eq!(display("_Z3fooi"), "foo(int)");
        assert_eq!(display("_ZN3foo3barEv.part.0"), "foo::bar().part.0");
        assert_eq!(display("_ZN3foo3barEv@@GLIBCXX_3.4"), "foo::bar()@@GLIBCXX_3.4");
    }

    #[test]
    fn leaves_other_names_alone() {
        for name in ["memcpy", "?f@@YAXXZ", "_Z", "_R", ""] {
            assert_eq!(display(name), name);
            assert_eq!(key(name), name);
        }
    }

    #[test]
    fn key_ignores_hashes_and_suffixes_but_not_generics() {
        assert_eq!(key("_RNvCs1F21stXub8a_6kernel3mix"), key("_RNvCs8xEFJqa6dYS_6kernel3mix"));
        assert_eq!(key("_ZN3foo17h05af221e174051e9E"), key("_ZN3foo17h0123456789abcdefE"));
        assert_eq!(key("_RINvCs1F21stXub8a_6kernel3mixmE"), "kernel::mix<u32>");
        assert_eq!(key("_RNvCs1F21stXub8a_6kernel3mix.llvm.123"), "kernel::mix");
        assert_eq!(key("f.part.0.cold"), "f");
        assert_eq!(key("f.constprop.2.isra.0"), "f");
        assert_eq!(key("f.other.1"), "f.other.1");
        assert_eq!(key(".cold"), ".cold");
    }

    #[test]
    fn a_symbol_and_a_pdb_name_get_one_key() {
        let grow_one = "_RNvMs4_NtCsfQUUnEvlYZE_5alloc7raw_vecINtB5_6RawVecmE8grow_oneCs1F21stXub8a_6kernel";
        let finish = "_RNvMs5_NtCsfQUUnEvlYZE_5alloc7raw_vecNtB5_11RawVecInner11finish_growCs1F21stXub8a_6kernel";
        for (symbol, pdb, expected) in [
            (
                grow_one,
                "alloc::raw_vec::RawVec<u32,alloc::alloc::Global>::grow_one<u32,alloc::alloc::Global>",
                "alloc::raw_vec::RawVec::grow_one<u32>",
            ),
            (
                grow_one,
                "alloc::raw_vec::RawVec::grow_one<u32,alloc::alloc::Global>",
                "alloc::raw_vec::RawVec::grow_one<u32>",
            ),
            (
                finish,
                "alloc::raw_vec::RawVecInner<alloc::alloc::Global>::finish_grow<alloc::alloc::Global>",
                "alloc::raw_vec::RawVecInner::finish_grow",
            ),
        ] {
            assert_eq!(key(symbol), expected);
            assert_eq!(key(pdb), expected);
        }
        assert_eq!(key("asmway::compare::closure$0::closure$0"), "asmway::compare::{closure#0}::{closure#0}");
        assert_eq!(key("a::f::async_fn$0"), "a::f::{closure#0}");
    }

    /// The symbol side as the demangler prints it.
    fn symbol_key(text: &str) -> String {
        rewrite(text, Style { display: false, demangled: true, fold: true }).unwrap()
    }

    #[test]
    fn types_and_generic_arguments_have_one_spelling() {
        for (symbol, pdb) in [
            (
                "core::ptr::drop_glue::<core::option::Option<i32>>",
                "core::ptr::drop_glue<enum2$<core::option::Option<i32> > >",
            ),
            ("a::f::<&str, &mut [u8]>", "a::f<ref$<str$>,ref_mut$<slice2$<u8> > >"),
            ("a::f::<[(u8, u16); 2], (u8,), ()>", "a::f<array$<tuple$<u8,u16>,2>,tuple$<u8>,tuple$<> >"),
            ("a::f::<*const u8, *mut !>", "a::f<ptr_const$<u8>,ptr_mut$<never$> >"),
            ("a::f::<fn(u8) -> u16, fn()>", "a::f<u16 (*)(u8),void (*)()>"),
            (
                "a::f::<alloc::boxed::Box<dyn core::any::Any + core::marker::Send>>",
                "a::f<alloc::boxed::Box<dyn$<core::any::Any,core::marker::Send>,alloc::alloc::Global> >",
            ),
            (
                "a::f::<dyn core::ops::function::Fn<(u8,), Output = u8>>",
                "a::f<dyn$<core::ops::function::Fn<tuple$<u8>,assoc$<Output,u8> > > >",
            ),
            ("a::f::<u32>::{closure#0}", "a::f::closure$0<u32>"),
            ("<a::T<u32>>::f::<u32>", "a::T<u32>::f<u32,u32>"),
            ("<a::V<u16>>::extend::<a::I>", "a::V::extend<u16,alloc::alloc::Global,a::I>"),
            ("<core::option::Option<u8>>::map::<u16>", "enum2$<core::option::Option<u8> >::map<u8,u16>"),
        ] {
            assert_eq!(symbol_key(symbol), key(pdb), "{symbol}");
        }
    }

    #[test]
    fn different_functions_keep_different_keys() {
        // An impl of a trait is only a number in a PDB.
        assert_eq!(key("a::impl$6::f"), "a::impl$6::f");
        assert_eq!(symbol_key("<a::T as b::U>::f"), "<a::T as b::U>::f");
        assert_eq!(symbol_key("<[u8]>::len"), "<[u8]>::len");
        assert_eq!(key("a::f<u32>"), "a::f<u32>");
        assert_ne!(key("a::T<u32>::f<u32>"), key("a::T<u32>::f<u64>"));
        assert_ne!(key("a::f<alloc::alloc::Global,u8>"), key("a::f<u8,alloc::alloc::Global>"));
        assert_ne!(key("_ZN5GuardC1Ev"), key("_ZN5GuardC2Ev"));
        // C++ keeps its arguments where they are.
        assert_eq!(key("ns::T<int>::f<int>"), "ns::T<int>::f<int>");
        assert_eq!(key("std::vector<int,std::allocator<int> >::f"), "std::vector<int,std::allocator<int>>::f");
    }

    #[test]
    fn displays_pdb_names_as_rust_writes_them() {
        for (pdb, shown) in [
            ("ref$<str$>", "&str"),
            ("enum2$<a::B>", "a::B"),
            ("a::f::closure$0", "a::f::{closure#0}"),
            ("a::f::async_fn$0", "a::f::{async_fn#0}"),
            (
                "a::g<tuple$<ptr_mut$<u8>,void (*)(ptr_mut$<u8>)>,array$<u8,4> >",
                "a::g<(*mut u8, fn(*mut u8)), [u8; 4]>",
            ),
            ("a::impl$3::f<enum2$<a::E<u8> > >", "a::impl$3::f<a::E<u8>>"),
        ] {
            assert_eq!(display(pdb), shown);
        }
        for name in ["std::vector<int,std::allocator<int> >::f", "`main'::`1'::fin$0", "a::f<u8,u16>"] {
            assert_eq!(display(name), name);
        }
    }

    #[test]
    fn damaged_names_stay_as_they_are() {
        let deep = "ref$<".repeat(10_000);
        let long = format!("_Z3f{}", "i".repeat(MAX_ITANIUM));
        assert_eq!(display(&long), long);
        assert_eq!(key(&long), long);
        // Each argument is twice the one before it, so the whole would be 2^30 names long.
        let doubled: String = ('0'..='9').chain('A'..='Z').take(30).map(|k| format!("S_IS{k}_S{k}_E")).collect();
        let doubled = format!("_Z1f1AIiiE{doubled}");
        assert_eq!(display(&doubled), doubled);
        let nested = format!("_Z1f{}i", "P".repeat(4000));
        assert_eq!(display(&nested), nested);
        for name in ["enum2$<a", "ref$<str$> >", "a::operator<<<u8>", "tuple$<u8]", "str$,str$", deep.as_str()] {
            assert_eq!(display(name), name);
            assert_eq!(key(name), name);
        }
    }

    #[test]
    fn knows_rust_functions_that_never_return() {
        let cases = [
            (BOUNDS, CheckKind::Bounds),
            ("_RNvNtNtCs8xEFJqa6dYS_4core5slice5index16slice_index_fail", CheckKind::Slice),
            ("_RNvNtCs8xEFJqa6dYS_4core6option13unwrap_failed", CheckKind::Unwrap),
            ("_RNvNtCsfQUUnEvlYZE_5alloc7raw_vec12handle_error", CheckKind::Allocation),
            ("_RNvNtCs8xEFJqa6dYS_4core9panicking5panic", CheckKind::Other),
            ("_ZN4core9panicking18panic_bounds_check17h0123456789abcdefE", CheckKind::Bounds),
            ("core::panicking::panic_const::panic_const_div_by_zero", CheckKind::Arithmetic),
            ("core::slice::index::slice_start_index_len_fail::do_panic::runtime", CheckKind::Slice),
            ("core::slice::copy_from_slice_impl::len_mismatch_fail", CheckKind::Slice),
            ("std::panicking::begin_panic<ref$<str$> >", CheckKind::Other),
            ("core::panicking::assert_failed::<fn() -> u8, i32>", CheckKind::Other),
        ];
        for (name, kind) in cases {
            assert_eq!(check_kind(name), Some(kind), "{name}");
        }
    }

    #[test]
    fn knows_c_and_cpp_functions_that_never_return() {
        let cases = [
            ("abort", CheckKind::Other),
            ("abort@GLIBC_2.2.5", CheckKind::Other),
            ("__imp_exit", CheckKind::Other),
            ("?terminate@@YAXXZ", CheckKind::Other),
            ("_ZSt9terminatev", CheckKind::Other),
            ("_ZSt20__throw_length_errorPKc", CheckKind::Allocation),
            ("_ZSt24__throw_out_of_range_fmtPKcz", CheckKind::Bounds),
            ("_ZSt17__throw_bad_allocv", CheckKind::Allocation),
            ("_ZSt19__throw_logic_errorPKc", CheckKind::Other),
            ("std::terminate", CheckKind::Other),
        ];
        for (name, kind) in cases {
            assert_eq!(check_kind(name), Some(kind), "{name}");
        }
    }

    #[test]
    fn other_names_are_no_checks() {
        for name in [
            "panic",
            "my::panic",
            "_RNvCs1F21stXub8a_6kernel5panic",
            "_RNvCs1F21stXub8a_6kernel3mix",
            "core::fmt::write",
            "_ZSt4sortv",
            "_ZSt99999999999999999999999x",
            "_ZSt",
            "a::b>",
            "memcpy",
        ] {
            assert_eq!(check_kind(name), None, "{name}");
        }
    }

    #[test]
    fn similar_names() {
        let names = ["app::parse_header", "app::Parser::parse", "app::write", "Vec<app::prase>::push"];
        assert_eq!(similar("prase_header", names), ["app::parse_header"]);
        assert_eq!(similar("Parse", names), ["app::Parser::parse"]);
        assert_eq!(similar("x", names), [""; 0]);
        assert_eq!(similar("", names), [""; 0]);
        let far =
            |one: &str, other: &str| distance(&one.chars().collect::<Vec<_>>(), &other.chars().collect::<Vec<_>>());
        assert_eq!((far("kitten", "sitting"), far("ab", "ba"), far("", "abc"), far("abc", "abc")), (3, 1, 3, 0));
    }
}
