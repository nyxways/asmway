//! What symbol names say.

use crate::model::CheckKind;
use rustc_demangle::try_demangle;

/// For people: demangled, without hashes.
#[must_use]
pub fn display(raw: &str) -> String {
    // LLVM adds it to a private name that another unit of the same crate uses.
    let raw = match raw.rsplit_once(".llvm.") {
        Some((head, hash)) if !hash.is_empty() && hash.bytes().all(|b| b.is_ascii_hexdigit() || b == b'@') => head,
        _ => raw,
    };
    match try_demangle(raw) {
        Ok(name) => format!("{name:#}{}", raw.get(name.as_str().len()..).unwrap_or_default()),
        Err(_) => raw.to_owned(),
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
        Ok(name) => format!("{name:#}"),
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
    fn leaves_other_names_alone() {
        for name in ["memcpy", "?f@@YAXXZ", "_ZN3foo3barEv", "enum2$<a::B>", "_R", ""] {
            assert_eq!(display(name), name);
            assert_eq!(key(name), name);
        }
    }

    #[test]
    fn key_ignores_hashes_and_suffixes_but_not_generics() {
        assert_eq!(key("_RNvCs1F21stXub8a_6kernel3mix"), key("_RNvCs8xEFJqa6dYS_6kernel3mix"));
        assert_eq!(key("_ZN3foo17h05af221e174051e9E"), key("_ZN3foo17h0123456789abcdefE"));
        assert_eq!(key("_RINvCs1F21stXub8a_6kernel3mixmE"), "kernel::mix::<u32>");
        assert_eq!(key("_RNvCs1F21stXub8a_6kernel3mix.llvm.123"), "kernel::mix");
        assert_eq!(key("f.part.0.cold"), "f");
        assert_eq!(key("f.constprop.2.isra.0"), "f");
        assert_eq!(key("f.other.1"), "f.other.1");
        assert_eq!(key(".cold"), ".cold");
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
}
