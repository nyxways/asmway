//! The commands that only read built files.

use std::fs;
use std::path::Path;
use std::thread;

use asmway_core::index::{self, Index, Source};
use asmway_core::model::{Evidence, Image};
use asmway_core::show::Detail;
use asmway_core::{chart, diff as stages, export as tree, names, rank, reasons, remarks, report, show as view};

use crate::Answer;
use crate::args::parse;
use crate::files::{Build, function, open};

/// Functions with findings that are shown without `--all`.
const SHOWN: usize = 20;

pub(crate) fn diff(args: &[String]) -> Result<Answer, String> {
    let args = parse(args, &["--all", "--json"], &["--function", "--old-remarks", "--new-remarks"])?;
    let [old, new] = args.plain.as_slice() else { return Err("asmway diff needs two files".to_owned()) };
    let (old, new) = thread::scope(|scope| {
        let old = scope.spawn(|| open(old));
        let new = open(new);
        (old.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic)), new)
    });
    let (old, new) = (old?, new?);
    let mut diffs = stages::diff((&old.image, &old.lines), (&new.image, &new.lines));
    if let Some(text) = args.value("--function") {
        let named = |name: &Option<String>| name.as_ref().is_some_and(|n| names::display(n).contains(text));
        diffs.retain(|d| named(&d.old_name) || named(&d.new_name));
        if diffs.is_empty() {
            return Err(format!("no function has {text} in its name"));
        }
    }
    let evidence = |build: Build, option| -> Result<(Image, Evidence), String> {
        let remarks = match args.value(option) {
            Some(path) => remarks::parse(&text_of(path)?),
            None => Vec::new(),
        };
        Ok((build.image, Evidence { lines: build.lines, remarks }))
    };
    let (old, new) = (evidence(old, "--old-remarks")?, evidence(new, "--new-remarks")?);
    reasons::attach(&mut diffs, (&old.0, &old.1), (&new.0, &new.1));
    rank::sort(&mut diffs);
    let code = if diffs.iter().any(|d| !d.findings.is_empty()) {
        1
    } else if report::unknown_mostly(&diffs) {
        3
    } else {
        0
    };
    let text = if args.has("--json") {
        report::json(&diffs) + "\n"
    } else {
        report::text(&diffs, (!args.has("--all")).then_some(SHOWN))
    };
    Ok(Answer { text, code })
}

pub(crate) fn text_of(path: &str) -> Result<String, String> {
    fs::read(path).map(|bytes| decode(&bytes)).map_err(|e| format!("{path}: {e}"))
}

/// A compiler's output can hold bytes of source files in any encoding. Windows PowerShell redirects to UTF-16.
fn decode(bytes: &[u8]) -> String {
    let Some(wide) = bytes.strip_prefix(&[0xff, 0xfe]) else { return String::from_utf8_lossy(bytes).into_owned() };
    let units = wide.as_chunks::<2>().0.iter().map(|&unit| u16::from_le_bytes(unit));
    char::decode_utf16(units).map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER)).collect()
}

pub(crate) fn show(args: &[String]) -> Result<String, String> {
    let args = parse(args, &["--full", "--chart"], &[])?;
    let [file, name] = args.plain.as_slice() else { return Err("asmway show needs a file and a function".to_owned()) };
    let build = open(file)?;
    let function = function(&build, name)?;
    let Build { image, lines, .. } = &build;
    let body = stages::body(image, function);
    if args.has("--chart") {
        return Ok(chart::chart(image, function, &body));
    }
    let detail = if args.has("--full") { Detail::Full } else { Detail::Outline };
    Ok(view::show(image, function, &body, lines, detail))
}

pub(crate) fn why(args: &[String]) -> Result<String, String> {
    let args = parse(args, &[], &[])?;
    let [file, name, offset] = args.plain.as_slice() else {
        return Err("asmway why needs a file, a function and an offset as show --full writes it".to_owned());
    };
    let digits = offset.trim_start_matches('@').trim_start_matches("0x");
    let offset = u64::from_str_radix(digits, 16).map_err(|_| format!("{offset} is no offset such as @1f"))?;
    let build = open(file)?;
    let function = function(&build, name)?;
    let Build { image, lines, .. } = &build;
    let body = stages::body(image, function);
    view::why(image, function, &body, lines, function.address.wrapping_add(offset))
        .ok_or_else(|| format!("no instruction starts at @{offset:x}"))
}

pub(crate) fn export(args: &[String]) -> Result<String, String> {
    let args = parse(args, &[], &[])?;
    let [file, folder] = args.plain.as_slice() else {
        return Err("asmway export needs a file and a folder".to_owned());
    };
    let root = Path::new(folder);
    // Files of an earlier export would stay among the new ones.
    if fs::read_dir(root).is_ok_and(|mut entries| entries.next().is_some()) {
        return Err(format!("{folder}: is not empty"));
    }
    let Build { image, lines, .. } = open(file)?;
    let mut files = tree::export(&image, &lines);
    let text = index::calls(&Index::new(vec![Source { name: file, image: &image, lines: &lines }]));
    files.push(tree::TextFile { path: "calls.txt".to_owned(), text });
    for file in &files {
        let path = root.join(&file.path);
        let written = path.parent().map_or(Ok(()), fs::create_dir_all).and_then(|()| fs::write(&path, &file.text));
        written.map_err(|e| format!("{}: {e}", path.display()))?;
    }
    Ok(format!("{}\n", root.join("index.md").display()))
}

#[cfg(test)]
mod tests {
    use super::decode;

    #[test]
    fn utf16_with_a_mark_and_else_utf8() {
        assert_eq!(decode(b"\xff\xfen\0o\0\xe9\0"), "noé");
        // Half a surrogate pair, and half a unit at the end.
        assert_eq!(decode(b"\xff\xfe\x00\xd8x"), "\u{fffd}");
        assert_eq!(decode(b"note\xff"), "note\u{fffd}");
    }
}
