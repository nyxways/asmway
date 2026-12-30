//! The commands that only read built files.

use std::fs;
use std::path::Path;
use std::thread;

use asmway_core::index::{self, Index, Source};
use asmway_core::model::{Evidence, Image};
use asmway_core::run::shares::{self, Profile};
use asmway_core::show::Detail;
use asmway_core::{
    chart, diff as stages, export as tree, fields, given, inlined, names, parallel, rank, reasons, remarks, report,
    show as view, sizes, types,
};

use crate::Answer;
use crate::args::Args;
use crate::files::{Build, function, open, open_with_types, quoted, unread, which, with_legend};
use crate::watch::profile_of;

/// How many of a kind are shown without `--all`.
const SHOWN: usize = 20;

pub(crate) fn diff(args: &Args) -> Result<Answer, String> {
    let [old, new] = args.plain.as_slice() else { return Err(args.needs("two files")) };
    let (old, new) = thread::scope(|scope| {
        let old = scope.spawn(|| open(old));
        let new = open(new);
        (old.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic)), new)
    });
    let (mut old, mut new) = (old?, new?);
    let mut profile = args.value("--profile").map(|path| profile_of(path, &old.image)).transpose()?;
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
    if let Some(profile) = &mut profile {
        profile.place(&old.image, &diffs);
        shares::order(&mut diffs, profile);
    }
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
        report::json(&diffs, profile.as_ref()) + "\n"
    } else {
        let shown = (!args.has("--all")).then_some(SHOWN);
        let mut text = report::text(&diffs, shown, profile.as_ref());
        // A shader is compiled into one function, so where in it is what its findings cannot say.
        if old.image.arch.is_shader() && new.image.arch.is_shader() {
            for diff in &diffs {
                let old_side = diff.pair.old.and_then(|at| old.image.functions.get(at));
                let new_side = diff.pair.new.and_then(|at| new.image.functions.get(at));
                if let (Some(before), Some(after)) = (old_side, new_side) {
                    text.push_str(&inlined::text(
                        (&old.image, before, &evidence.0.lines),
                        (&new.image, after, &evidence.1.lines),
                        shown,
                    ));
                }
            }
        }
        with_legend(text, [&old, &new])
    };
    Ok(Answer { text, code })
}

pub(crate) fn text_of(path: &str) -> Result<String, String> {
    fs::read(path).map(|bytes| decode(&bytes)).map_err(|e| unread(Path::new(path), &e))
}

/// A compiler's output can hold bytes of source files in any encoding. Windows PowerShell redirects to UTF-16.
fn decode(bytes: &[u8]) -> String {
    let Some(wide) = bytes.strip_prefix(&[0xff, 0xfe]) else { return String::from_utf8_lossy(bytes).into_owned() };
    let units = wide.as_chunks::<2>().0.iter().map(|&unit| u16::from_le_bytes(unit));
    char::decode_utf16(units).map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER)).collect()
}

pub(crate) fn unused(args: &Args) -> Result<String, String> {
    let [file] = args.plain.as_slice() else { return Err(args.needs("a file")) };
    let (build, types) = open_with_types(file)?;
    let image = &build.image;
    let profile = args.value("--profile").map(|path| profile_of(path, image)).transpose()?;
    let index = Index::of_names(vec![Source { name: file, image, lines: &build.lines }]);
    let found = index.unused(&types, profile.as_ref());
    if args.has("--json") {
        return Ok(index::unused_json(&found, profile.as_ref()));
    }
    let limit = (!args.has("--all")).then_some(SHOWN);
    Ok(with_legend(index::unused(&found, profile.as_ref(), limit), [&build]))
}

/// `show <file>`: the functions with their sizes.
fn sizes_of(file: &str, args: &Args) -> Result<String, String> {
    if let Some(option) = ["--full", "--chart", "--profile", "--hot"].iter().find(|option| args.has(option)) {
        return Err(format!("{option} goes with a function:\n  asmway show {} <function> {option}", quoted(file)));
    }
    let build = open(file)?;
    let limit = (!args.has("--all")).then_some(SHOWN);
    Ok(with_legend(sizes::text(&build.image, &build.lines, limit), [&build]))
}

pub(crate) fn show(args: &Args) -> Result<String, String> {
    let (file, name) = match args.plain.as_slice() {
        [file] => return sizes_of(file, args),
        [file, name] => (file, name),
        _ => return Err(which(args, "function")),
    };
    if args.has("--all") {
        return Err("--all goes without a function".to_owned());
    }
    if args.has("--chart") && args.has("--profile") {
        return Err("--profile goes without --chart".to_owned());
    }
    if args.has("--hot") && !args.has("--profile") {
        return Err(format!(
            "--hot needs a profile:\n  asmway profile {file} --save times.json\n  asmway show {file} {} --hot --profile times.json",
            quoted(name)
        ));
    }
    if args.has("--chart") {
        let build = open(file)?;
        let image = &build.image;
        let function = function(&build, name)?;
        let mut body = stages::body(image, function);
        image.label_body(&mut body);
        return Ok(with_legend(chart::chart(image, function, &body), [&build]));
    }
    let (build, types) = open_with_types(file)?;
    let Build { image, lines, .. } = &build;
    let function = function(&build, name)?;
    let mut body = stages::body(image, function);
    image.label_body(&mut body);
    let fields = fields::of(image, function, &body.cfg, &types);
    let profile = args.value("--profile").map(|path| profile_of(path, image)).transpose()?;
    let head = profile.as_ref().map(Profile::head).unwrap_or_default();
    let time = profile.as_ref().map(|profile| view::Time { profile, hot: args.has("--hot") });
    if !args.has("--full") {
        let text = view::with_profile(image, function, &body, lines, &fields, Detail::Outline, time);
        return Ok(with_legend(format!("{head}{text}"), [&build]));
    }
    let locals = types::locals(&types, function, image.arch);
    let between = if locals.is_empty() { "" } else { "\n" };
    let code = view::with_profile(image, function, &body, lines, &fields, Detail::Full, time);
    Ok(with_legend(format!("{head}{locals}{between}{code}"), [&build]))
}

fn offsets(file: &str, name: &str) -> String {
    format!("asmway show {} {} --full writes them", quoted(file), quoted(name))
}

pub(crate) fn why(args: &Args) -> Result<String, String> {
    let [file, name, offset] = args.plain.as_slice() else {
        return Err(args.needs("a file, a function and an offset"));
    };
    let digits = offset.trim_start_matches('@').trim_start_matches("0x");
    let offset = u64::from_str_radix(digits, 16)
        .map_err(|_| format!("{offset} is not an offset such as @1f\n{}", offsets(file, name)))?;
    let (build, types) = open_with_types(file)?;
    let function = function(&build, name)?;
    let Build { image, lines, .. } = &build;
    let mut body = stages::body(image, function);
    image.label_body(&mut body);
    let fields = fields::of(image, function, &body.cfg, &types);
    view::why(image, function, &body, lines, &fields, function.address.wrapping_add(offset))
        .map(|text| with_legend(text, [&build]))
        .ok_or_else(|| format!("no instruction starts at @{offset:x}\n{}", offsets(file, name)))
}

pub(crate) fn export(args: &Args) -> Result<String, String> {
    let [file, folder] = args.plain.as_slice() else {
        return Err(args.needs("a file and a new folder"));
    };
    let root = Path::new(folder);
    // Files of an earlier export would stay among the new ones.
    if fs::read_dir(root).is_ok_and(|mut entries| entries.next().is_some()) {
        return Err(format!("{folder}: is not empty, give a new folder"));
    }
    let (build, types) = open_with_types(file)?;
    let Build { image, lines, .. } = &build;
    let mut files = tree::export(image, lines, &types, args.has("--all"));
    let text = index::calls(&Index::new(vec![Source { name: file, image, lines }]));
    files.push(tree::TextFile { path: "calls.txt".to_owned(), text });
    let write = |file: &tree::TextFile| {
        let path = root.join(&file.path);
        let text = with_legend(file.text.clone(), [&build]);
        let written = path.parent().map_or(Ok(()), fs::create_dir_all).and_then(|()| fs::write(&path, text));
        written.map_err(|e| format!("{}: {e}", path.display()))
    };
    parallel::map(files.len(), |at| files.get(at).map_or(Ok(()), write)).into_iter().collect::<Result<(), _>>()?;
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
