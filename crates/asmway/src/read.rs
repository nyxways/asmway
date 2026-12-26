//! The commands that only read built files.

use std::fs;
use std::path::Path;
use std::thread;

use asmway_core::index::{self, Index, Source};
use asmway_core::model::{Evidence, Function, Image};
use asmway_core::show::Detail;
use asmway_core::types::Types;
use asmway_core::{
    chart, diff as stages, export as tree, fields, given, names, rank, reasons, remarks, report, show as view, types,
};

use crate::Answer;
use crate::args::parse;
use crate::files::{Build, function, open, with_legend};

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
    let (mut old, mut new) = (old?, new?);
    let mut diffs = stages::diff((&old.image, &old.lines), (&new.image, &new.lines));
    let named_by_user = |image: &Image, at: Option<usize>| image.functions.get(at?).and_then(|f| image.title(f));
    if let Some(text) = args.value("--function") {
        let named = |name: &Option<String>| name.as_ref().is_some_and(|n| names::display(n).contains(text));
        diffs.retain(|d| {
            let (old, new) = (named_by_user(&old.image, d.pair.old), named_by_user(&new.image, d.pair.new));
            [&d.old_name, &d.new_name, &old, &new].into_iter().any(named)
        });
        if diffs.is_empty() {
            return Err(format!("no function has {text} in its name"));
        }
    }
    let evidence = |build: &mut Build, option| -> Result<Evidence, String> {
        let remarks = match args.value(option) {
            Some(path) => remarks::parse(&text_of(path)?),
            None => Vec::new(),
        };
        Ok(Evidence { lines: std::mem::take(&mut build.lines), remarks })
    };
    let evidence = (evidence(&mut old, "--old-remarks")?, evidence(&mut new, "--new-remarks")?);
    reasons::attach(&mut diffs, (&old.image, &evidence.0), (&new.image, &evidence.1));
    rank::sort(&mut diffs);
    // Last, because the pairs and the order go by the names of the files.
    given::label_diffs(&mut diffs, &old.image, &new.image);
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
        with_legend(report::text(&diffs, (!args.has("--all")).then_some(SHOWN)), [&old, &new])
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

/// Both take long for a large build, so they are read at once.
fn with_types<'a>(build: &'a Build, name: &str) -> Result<(&'a Function, Types), String> {
    thread::scope(|scope| {
        let types = scope.spawn(|| build.types());
        let function = function(build, name)?;
        Ok((function, types.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic))))
    })
}

pub(crate) fn show(args: &[String]) -> Result<String, String> {
    let args = parse(args, &["--full", "--chart"], &[])?;
    let [file, name] = args.plain.as_slice() else { return Err("asmway show needs a file and a function".to_owned()) };
    let build = open(file)?;
    let Build { image, lines, .. } = &build;
    if args.has("--chart") {
        let function = function(&build, name)?;
        let mut body = stages::body(image, function);
        image.label_body(&mut body);
        return Ok(with_legend(chart::chart(image, function, &body), [&build]));
    }
    let (function, types) = with_types(&build, name)?;
    let mut body = stages::body(image, function);
    image.label_body(&mut body);
    let fields = fields::of(image, function, &body.cfg, &types);
    if !args.has("--full") {
        return Ok(with_legend(view::show(image, function, &body, lines, &fields, Detail::Outline), [&build]));
    }
    let locals = types::locals(&types, function, image.arch);
    let between = if locals.is_empty() { "" } else { "\n" };
    let code = view::show(image, function, &body, lines, &fields, Detail::Full);
    Ok(with_legend(format!("{locals}{between}{code}"), [&build]))
}

pub(crate) fn why(args: &[String]) -> Result<String, String> {
    let args = parse(args, &[], &[])?;
    let [file, name, offset] = args.plain.as_slice() else {
        return Err("asmway why needs a file, a function and an offset as show --full writes it".to_owned());
    };
    let digits = offset.trim_start_matches('@').trim_start_matches("0x");
    let offset = u64::from_str_radix(digits, 16).map_err(|_| format!("{offset} is no offset such as @1f"))?;
    let build = open(file)?;
    let (function, types) = with_types(&build, name)?;
    let Build { image, lines, .. } = &build;
    let mut body = stages::body(image, function);
    image.label_body(&mut body);
    let fields = fields::of(image, function, &body.cfg, &types);
    view::why(image, function, &body, lines, &fields, function.address.wrapping_add(offset))
        .map(|text| with_legend(text, [&build]))
        .ok_or_else(|| format!("no instruction starts at @{offset:x}"))
}

pub(crate) fn export(args: &[String]) -> Result<String, String> {
    let args = parse(args, &["--all"], &[])?;
    let [file, folder] = args.plain.as_slice() else {
        return Err("asmway export needs a file and a folder".to_owned());
    };
    let root = Path::new(folder);
    // Files of an earlier export would stay among the new ones.
    if fs::read_dir(root).is_ok_and(|mut entries| entries.next().is_some()) {
        return Err(format!("{folder}: is not empty"));
    }
    let build = open(file)?;
    let Build { image, lines, .. } = &build;
    let mut files = tree::export(image, lines, &build.types(), args.has("--all"));
    let text = index::calls(&Index::new(vec![Source { name: file, image, lines }]));
    files.push(tree::TextFile { path: "calls.txt".to_owned(), text });
    for file in files {
        let path = root.join(&file.path);
        let text = with_legend(file.text, [&build]);
        let written = path.parent().map_or(Ok(()), fs::create_dir_all).and_then(|()| fs::write(&path, text));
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
