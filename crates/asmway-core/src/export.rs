//! A build as a tree of files.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

use crate::model::{Body, Function, Image, Lines};
use crate::reasons::{is_users, normal};
use crate::types::{self, Types};
use crate::{describe, diff, fields, show};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextFile {
    /// With `/` between the parts, relative, and safe on Windows.
    pub path: String,
    pub text: String,
}

const INDEX: &str = "index.md";
/// The index of the functions in no folder, when each folder has its own.
const ROOT_INDEX: &str = "index~no-crate.md";
const TYPES: &str = "types.txt";
const GLOBALS: &str = "globals.txt";
const NO_FOLDER: &str = "no crate";
/// With more functions than this, each top folder gets an index of its own.
const MAX_ROWS: usize = 300;
/// A function without loops and with fewer instructions than this is read faster than its outline.
const MIN_OUTLINE: usize = 20;
/// Both in UTF-16 units, which is what Windows counts.
const MAX_PART: usize = 60;
const MAX_PATH: usize = 180;

/// What an index says of a written function.
struct Row {
    /// How many instructions are in loops.
    work: usize,
    title: String,
    file: TextFile,
    /// The columns after the name.
    cells: String,
}

/// `index.md` first, then the indexes of folders if there are any, then one file for each function. With debug
/// information, a function without a line in a file of the user is only counted. The types and the variables that `types`
/// describes come last, those of libraries only with `all`, as far as nothing of the user has them.
#[must_use]
pub fn export(image: &Image, lines: &Lines, types: &Types, all: bool) -> Vec<TextFile> {
    let users: Vec<bool> = lines.files.iter().map(|file| is_users(&normal(file))).collect();
    let mut rows = Vec::new();
    let mut skipped = Vec::new();
    let mut written = BTreeSet::new();
    for entry in entries(image) {
        let source = user_source(lines, &users, entry.function);
        if source.is_empty() && !lines.ranges.is_empty() {
            skipped.push(entry.path);
            continue;
        }
        let body = diff::body(image, entry.function);
        let main = main_loop(&body).and_then(|at| body.shapes.get(at)).map(describe::shape).unwrap_or_default();
        let in_loops: BTreeSet<usize> = body.loops.iter().flat_map(|l| l.blocks.iter().copied()).collect();
        written.insert(entry.function.address);
        let text = page(image, lines, types, &entry, &body, &source);
        rows.push(Row {
            work: in_loops.iter().map(|&block| body.cfg.insns_of(block).len()).sum(),
            cells: format!("{} | {} | {}", body.cfg.insns.len(), body.loops.len(), cell(&main)),
            title: entry.title,
            file: TextFile { path: entry.path, text },
        });
    }
    // Stable, so that the order by name stays among equals.
    rows.sort_by_key(|row| Reverse(row.work));

    let mut index = format!("{}\n", plural(rows.len(), "function"));
    let mut indexes = Vec::new();
    if rows.len() > MAX_ROWS && rows.iter().any(|row| top(&row.file.path).is_some()) {
        index.push('\n');
        for (folder, rows) in by_folder(rows.iter().map(|row| (row.file.path.as_str(), row))) {
            let path = folder.map_or_else(|| ROOT_INDEX.to_owned(), |folder| format!("{folder}/{INDEX}"));
            let name = folder.map_or_else(|| NO_FOLDER.to_owned(), code);
            let count = plural(rows.len(), "function");
            index.push_str(&format!("- [{name}]({}): {count}\n", url(&path)));
            let text = format!("{count}\n{}", table(&rows, folder));
            indexes.push(TextFile { path, text });
        }
    } else if !rows.is_empty() {
        index.push_str(&table(&rows.iter().collect::<Vec<_>>(), None));
    }
    if !skipped.is_empty() {
        let count = plural(skipped.len(), "function");
        index.push_str(&format!("\n## Not written: {count} of libraries\n\n"));
        for (folder, paths) in by_folder(skipped.iter().map(|path| (path.as_str(), path))) {
            let name = folder.map_or_else(|| NO_FOLDER.to_owned(), code);
            index.push_str(&format!("- {name}: {}\n", paths.len()));
        }
    }

    let mut files = vec![TextFile { path: INDEX.to_owned(), text: index }];
    files.extend(indexes);
    files.extend(rows.into_iter().map(|row| row.file));
    let own = types::own_globals(image, types);
    let used = types::used(types, &written, &own);
    let globals = types::globals(image, types, (!all && !types.globals.is_empty()).then_some(&own));
    for (path, text) in [(TYPES, types::list(types, (!all).then_some(&used))), (GLOBALS, globals)] {
        if !text.is_empty() {
            files.push(TextFile { path: path.to_owned(), text });
        }
    }
    files
}

/// The table of an index that is in `folder`, or at the top.
fn table(rows: &[&Row], folder: Option<&str>) -> String {
    let mut table = "\n| Function | Instructions | Loops | Main loop |\n|---|---:|---:|---|\n".to_owned();
    for row in rows {
        let path = row.file.path.as_str();
        let link = match (folder, path.split_once('/')) {
            (Some(folder), Some((own, rest))) if own == folder => rest.to_owned(),
            // The same folder to Windows and another one elsewhere.
            (Some(_), _) => format!("../{path}"),
            (None, _) => path.to_owned(),
        };
        table.push_str(&format!("| [{}]({}) | {} |\n", cell(&code(&row.title)), url(&link), row.cells));
    }
    table
}

fn top(path: &str) -> Option<&str> {
    path.split_once('/').map(|(folder, _)| folder)
}

/// A folder and what is in it.
type InFolder<'a, T> = (Option<&'a str>, Vec<T>);

/// By top folder, without regard to case as Windows has it, and what is in no folder last.
fn by_folder<'a, T>(items: impl Iterator<Item = (&'a str, T)>) -> Vec<InFolder<'a, T>> {
    let mut folders: BTreeMap<(bool, String), InFolder<'a, T>> = BTreeMap::new();
    for (path, item) in items {
        let folder = top(path);
        let key = (folder.is_none(), folder.unwrap_or_default().to_lowercase());
        folders.entry(key).or_insert_with(|| (folder, Vec::new())).1.push(item);
    }
    folders.into_values().collect()
}

/// The user's files that the code of the function comes from, each with its first and last line: `src/lib.rs:12-40`.
fn user_source(lines: &Lines, users: &[bool], function: &Function) -> Vec<String> {
    let end = function.address.saturating_add(function.size.max(1));
    let from = lines.ranges.partition_point(|r| r.end <= function.address);
    let ranges = lines.ranges.iter().skip(from).take_while(|r| r.address < end);
    let mut spans: BTreeMap<usize, Option<(u32, u32)>> = BTreeMap::new();
    for frame in ranges.flat_map(|r| &r.frames) {
        let Some(file) = frame.file.filter(|&file| users.get(file) == Some(&true)) else { continue };
        let span = spans.entry(file).or_default();
        if frame.line > 0 {
            let (first, last) = span.unwrap_or((frame.line, frame.line));
            *span = Some((first.min(frame.line), last.max(frame.line)));
        }
    }
    spans
        .into_iter()
        .filter_map(|(file, span)| {
            let path = lines.files.get(file)?.replace('\\', "/");
            Some(match span {
                None => path,
                Some((first, last)) if first == last => format!("{path}:{first}"),
                Some((first, last)) => format!("{path}:{first}-{last}"),
            })
        })
        .collect()
}

fn page(image: &Image, lines: &Lines, types: &Types, entry: &Entry<'_>, body: &Body, source: &[String]) -> String {
    let function = entry.function;
    let mut text = format!("# {}\n\n", code(&entry.title));
    if !source.is_empty() {
        let source: Vec<String> = source.iter().map(|one| code(one)).collect();
        text.push_str(&format!("{}\n\n", source.join(", ")));
    }
    text.push_str(&format!(
        "{}, {}, {}\n",
        plural(usize::try_from(function.size).unwrap_or(usize::MAX), "byte"),
        plural(body.cfg.insns.len(), "instruction"),
        plural(body.loops.len(), "loop"),
    ));
    let fields = fields::of(image, function, &body.cfg, types);
    let locals = types::locals(types, function, image.arch);
    if !locals.is_empty() {
        section(&mut text, "Variables", "text", &locals);
    }
    if !body.loops.is_empty() || body.cfg.insns.len() >= MIN_OUTLINE {
        section(
            &mut text,
            "Outline",
            "text",
            &show::show(image, function, body, lines, &fields, show::Detail::Outline),
        );
    }
    section(&mut text, "Code", "asm", &show::show(image, function, body, lines, &fields, show::Detail::Full));
    text
}

fn section(text: &mut String, title: &str, language: &str, content: &str) {
    // A fence has to be longer than any run of backticks inside it.
    let fence = "`".repeat(longest_backticks(content).saturating_add(1).max(3));
    let end = if content.is_empty() || content.ends_with('\n') { "" } else { "\n" };
    text.push_str(&format!("\n## {title}\n\n{fence}{language}\n{content}{end}{fence}\n"));
}

fn longest_backticks(text: &str) -> usize {
    text.split(|c| c != '`').map(str::len).max().unwrap_or(0)
}

fn plural(count: usize, what: &str) -> String {
    let s = if count == 1 { "" } else { "s" };
    format!("{count} {what}{s}")
}

/// A name as a code span, so that `<T>` is not read as HTML.
fn code(name: &str) -> String {
    let name: String = name.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    let longest = longest_backticks(&name);
    if longest == 0 {
        return format!("`{name}`");
    }
    let fence = "`".repeat(longest.saturating_add(1));
    format!("{fence} {name} {fence}")
}

fn cell(text: &str) -> String {
    text.replace('|', "\\|").replace(['\n', '\r'], " ")
}

/// A path as a Markdown link target.
fn url(path: &str) -> String {
    let mut url = String::new();
    for byte in path.bytes() {
        if byte.is_ascii_alphanumeric() || b"/._-~".contains(&byte) {
            url.push(char::from(byte));
        } else {
            url.push_str(&format!("%{byte:02X}"));
        }
    }
    url
}

/// The loop that stands for the function: the innermost, then the one that gets furthest in a turn.
fn main_loop(body: &Body) -> Option<usize> {
    let depth = |mut at: usize| {
        let mut depth = 0usize;
        // Bounded, so that parents in a circle end too.
        while depth < body.loops.len() {
            let Some(parent) = body.loops.get(at).and_then(|l| l.parent) else { break };
            at = parent;
            depth += 1;
        }
        depth
    };
    body.shapes
        .iter()
        .enumerate()
        .take(body.loops.len())
        .max_by_key(|&(at, shape)| {
            let by_copies = u64::from(shape.copies.max(1)) * u64::from(shape.packed.max(4));
            (depth(at), shape.stride.unwrap_or(by_copies), shape.packed, shape.insns, Reverse(at))
        })
        .map(|(at, _)| at)
}

struct Entry<'a> {
    function: &'a Function,
    /// The display name.
    title: String,
    path: String,
}

/// Named functions by path, then the others by address.
fn entries(image: &Image) -> Vec<Entry<'_>> {
    struct Draft<'a> {
        function: &'a Function,
        named: bool,
        title: String,
        folders: Vec<String>,
        stem: String,
        tag: String,
        plain: String,
        cut: bool,
    }

    let mut drafts = Vec::new();
    let mut taken: BTreeMap<String, u32> = BTreeMap::new();
    for function in &image.functions {
        let raw = function.name.as_deref().filter(|n| !n.is_empty());
        let name = image.title(function).filter(|n| !n.is_empty());
        let offset = format!("{:#x}", function.address.wrapping_sub(image.base));
        let named = name.is_some();
        let title = name.unwrap_or_else(|| offset.clone());
        let (folders, stem) = if named { layout(&title) } else { (Vec::new(), offset.clone()) };
        let tag = format!("{:08x}", fnv1a(raw.unwrap_or(&offset)));
        let (plain, mut cut) = join(&folders, &stem, None);
        // The names of the indexes are not for functions; a tag tells them apart, as for a name that was cut.
        cut |= stem.eq_ignore_ascii_case("index") || stem.eq_ignore_ascii_case("index~no-crate");
        let count = taken.entry(plain.to_lowercase()).or_default();
        *count = count.saturating_add(1);
        drafts.push(Draft { function, named, title, folders, stem, tag, plain, cut });
    }

    let mut used = BTreeSet::new();
    let mut entries = Vec::new();
    for draft in drafts {
        let shared = taken.get(&draft.plain.to_lowercase()).is_some_and(|&n| n > 1);
        let mut path =
            if shared || draft.cut { join(&draft.folders, &draft.stem, Some(&draft.tag)).0 } else { draft.plain };
        // The same raw name twice, as with local functions of C: the address tells them apart.
        let mut again = 0u32;
        while !used.insert(path.to_lowercase()) {
            let tag = format!("{}-{:x}-{again}", draft.tag, draft.function.address.wrapping_sub(image.base));
            path = join(&draft.folders, &draft.stem, Some(&tag)).0;
            again = again.wrapping_add(1);
        }
        entries.push((draft.named, Entry { function: draft.function, title: draft.title, path }));
    }
    entries.sort_by(|(a_named, a), (b_named, b)| {
        let by_path = || if *a_named { a.path.cmp(&b.path) } else { a.function.address.cmp(&b.function.address) };
        b_named.cmp(a_named).then_with(by_path)
    });
    entries.into_iter().map(|(_, entry)| entry).collect()
}

/// The path, and whether something had to be cut off it.
fn join(folders: &[String], stem: &str, tag: Option<&str>) -> (String, bool) {
    let suffix = tag.map(|t| format!("~{t}")).unwrap_or_default();
    let room = MAX_PART.saturating_sub(suffix.len() + ".md".len());
    let short = prefix(stem, room);
    let mut cut = short.len() < stem.len();
    let file = format!("{short}{suffix}.md");
    let mut length = units(&file);
    let fits = |folder: &&String| {
        length = length.saturating_add(units(folder) + 1);
        length <= MAX_PATH
    };
    let keep = folders.iter().take_while(fits).count();
    cut |= keep < folders.len();
    let mut path = String::new();
    for folder in folders.iter().take(keep) {
        path.push_str(folder);
        path.push('/');
    }
    path.push_str(&file);
    (path, cut)
}

fn units(text: &str) -> usize {
    text.chars().map(char::len_utf16).sum()
}

/// The longest start of `text` with at most `max` UTF-16 units.
fn prefix(text: &str, max: usize) -> &str {
    let mut length = 0;
    for (at, c) in text.char_indices() {
        length += c.len_utf16();
        if length > max {
            return text.get(..at).unwrap_or_default();
        }
    }
    text
}

fn fnv1a(text: &str) -> u32 {
    text.bytes().fold(0x811c_9dc5, |hash, byte| (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193))
}

/// The folders and the file name without `.md` of a display name.
fn layout(display: &str) -> (Vec<String>, String) {
    // Each part, and whether it is known to be a type.
    let mut parts: Vec<(String, bool)> = Vec::new();
    for (at, part) in split(display, "::").into_iter().enumerate() {
        match part.strip_prefix('<').and_then(|p| p.strip_suffix('>')) {
            Some(inner) if at == 0 => qualified(inner, &mut parts),
            // Generic arguments after `::`.
            _ if part.starts_with('<') => {}
            _ => parts.push((without_generics(part).to_owned(), part.starts_with(|c: char| c.is_ascii_uppercase()))),
        }
    }
    // A type and what is in it make one file name.
    let file_from = parts.iter().position(|p| p.1).unwrap_or_else(|| parts.len().saturating_sub(1));
    let (folders, file) = parts.split_at_checked(file_from).unwrap_or_default();
    let stem = file.iter().map(|p| p.0.as_str()).collect::<Vec<_>>().join(".");
    (folders.iter().map(|p| folder(&p.0)).collect(), safe(&stem))
}

/// What is between the brackets of `<Type>::f` or `<Type as Trait>::f`.
fn qualified(inner: &str, parts: &mut Vec<(String, bool)>) {
    let sides = split(inner, " as ");
    let own = sides.first().copied().unwrap_or_default();
    // `[u8]`, `&str` or `dyn a::B` are no paths to take apart.
    let is_path = split(own, " ").len() == 1 && own.starts_with(|c: char| c.is_alphabetic() || c == '_');
    let path = if is_path { split(own, "::") } else { vec![own] };
    parts.extend(path.into_iter().map(|p| (without_generics(p).to_owned(), false)));
    if let Some(last) = parts.last_mut() {
        last.1 = true;
        if let Some(name) = sides.get(1).and_then(|t| split(t, "::").into_iter().rfind(|p| !p.starts_with('<'))) {
            last.0 = format!("{}.as.{}", last.0, without_generics(name));
        }
    }
}

/// Whether the `<` or `>` after `head` belongs to an arrow or a C++ operator and is no bracket.
fn is_operator(head: &str) -> bool {
    head.ends_with('-') || ["operator", "operator<", "operator>", "operator="].iter().any(|o| head.ends_with(o))
}

/// Splits at `separator` where it is in no brackets.
fn split<'a>(text: &'a str, separator: &str) -> Vec<&'a str> {
    let mut parts = Vec::new();
    let mut depth = 0usize;
    let mut start = 0;
    for (at, c) in text.char_indices() {
        let head = text.get(..at).unwrap_or_default();
        match c {
            '<' | '>' if is_operator(head) => {}
            '<' | '(' | '[' | '{' => depth = depth.saturating_add(1),
            '>' | ')' | ']' | '}' => depth = depth.saturating_sub(1),
            _ => {}
        }
        if depth == 0 && at >= start && text.get(at..).is_some_and(|rest| rest.starts_with(separator)) {
            parts.push(text.get(start..at).unwrap_or_default());
            start = at + separator.len();
        }
    }
    parts.push(text.get(start..).unwrap_or_default());
    parts
}

/// Without the generic arguments at the end of one part.
fn without_generics(part: &str) -> &str {
    if !part.ends_with('>') {
        return part;
    }
    let mut depth = 0usize;
    for (at, c) in part.char_indices().rev() {
        if !matches!(c, '<' | '>') || is_operator(part.get(..at).unwrap_or_default()) {
            continue;
        }
        if c == '>' {
            depth = depth.saturating_add(1);
        } else {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                return part.get(..at).filter(|head| !head.is_empty()).unwrap_or(part);
            }
        }
    }
    part
}

/// One part of a path that Windows takes, of any length.
fn safe(part: &str) -> String {
    let mapped: String = part
        .chars()
        .map(|c| if c.is_control() || c.is_whitespace() || "<>:\"/\\|?*".contains(c) { '_' } else { c })
        .collect();
    let mut name = mapped.trim_end_matches('.').to_owned();
    if name.is_empty() {
        name.push('_');
    }
    // Windows reserves these with any extension too.
    let stem = name.split('.').next().unwrap_or_default().to_lowercase();
    let numbered = stem.strip_prefix("com").or_else(|| stem.strip_prefix("lpt"));
    let reserved = matches!(stem.as_str(), "con" | "prn" | "aux" | "nul" | "conin$" | "conout$")
        || numbered.is_some_and(|n| n.chars().count() == 1 && n.chars().all(|c| "0123456789¹²³".contains(c)));
    if reserved {
        let at = name.find('.').unwrap_or(name.len());
        name.insert(at, '_');
    }
    name
}

fn folder(part: &str) -> String {
    let mut name = safe(part);
    // A folder `a.md` would be in the way of the file of `a`.
    if name.to_lowercase().ends_with(".md") {
        let at = name.len().saturating_sub(3);
        name.replace_range(at..=at, "_");
    }
    if units(&name) <= MAX_PART {
        return name;
    }
    // The hash of the part, not of the function, keeps the functions of one module together.
    format!("{}~{:08x}", prefix(&name, MAX_PART - 9), fnv1a(part))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Frame, LineRange, Segment, Variable};
    use crate::types::{Field, Global, Local, Type, TypeKind};

    fn image(names: &[Option<&str>]) -> Image {
        let functions = (0u64..)
            .zip(names)
            .map(|(at, name)| Function { address: 0x1000 + at, size: 1, name: name.map(str::to_owned) })
            .collect();
        Image {
            segments: vec![Segment {
                address: 0x1000,
                bytes: vec![0xc3; names.len()],
                executable: true,
                writable: false,
            }],
            functions,
            base: 0x1000,
            ..Image::default()
        }
    }

    /// Functions one after the other, each with its bytes.
    fn image_of(code: &[(&str, &[u8])]) -> Image {
        let mut functions = Vec::new();
        let mut bytes = Vec::new();
        for &(name, own) in code {
            let address = 0x1000 + bytes.len() as u64;
            functions.push(Function { address, size: own.len() as u64, name: Some(name.to_owned()) });
            bytes.extend_from_slice(own);
        }
        Image {
            segments: vec![Segment { address: 0x1000, bytes, executable: true, writable: false }],
            functions,
            base: 0x1000,
            ..Image::default()
        }
    }

    fn range(address: u64, end: u64, frames: &[(usize, u32)]) -> LineRange {
        let frames = frames.iter().map(|&(file, line)| Frame { file: Some(file), line, function: None }).collect();
        LineRange { address, end, frames }
    }

    fn paths(names: &[Option<&str>]) -> Vec<String> {
        entries(&image(names)).into_iter().map(|e| e.path).collect()
    }

    fn one(name: &str) -> String {
        paths(&[Some(name)]).remove(0)
    }

    #[test]
    fn modules_are_folders_and_types_join_their_functions() {
        assert_eq!(one("alloc::raw_vec::RawVec::grow_one"), "alloc/raw_vec/RawVec.grow_one.md");
        assert_eq!(one("<alloc::raw_vec::RawVec<u32>>::grow_one"), "alloc/raw_vec/RawVec.grow_one.md");
        assert_eq!(one("<alloc::vec::Vec<u32> as core::ops::Drop>::drop"), "alloc/vec/Vec.as.Drop.drop.md");
        assert_eq!(one("kernel::mix::<a::B>"), "kernel/mix.md");
        assert_eq!(one("<[u8]>::len"), "[u8].len.md");
        assert_eq!(one("a::operator<<"), "a/operator__.md");
        assert_eq!(one("memcpy"), "memcpy.md");
        assert_eq!(one("?f@@YAXXZ"), "_f@@YAXXZ.md");
    }

    #[test]
    fn names_are_safe_on_windows() {
        assert_eq!(one("con::aux"), "con_/aux_.md");
        assert_eq!(one("COM1.cold"), "COM1_.cold.md");
        assert_eq!(one("a.md::f"), "a_md/f.md");
        assert_eq!(one("..::x. ."), "_/x._.md");
        assert_eq!(one("a\n\"b"), "a__b.md");
        assert_eq!(one("::"), "_/_.md");
    }

    #[test]
    fn equal_paths_get_the_hash_of_their_raw_name() {
        assert_eq!(fnv1a("a"), 0xe40c_292c);
        let mut expected = [("F", "F"), ("f", "f::<u16>"), ("f", "f::<u8>")]
            .map(|(stem, raw)| format!("{stem}~{:08x}.md", fnv1a(raw)));
        expected.sort();
        assert_eq!(paths(&[Some("f::<u8>"), Some("f::<u16>"), Some("F")]), expected);
        assert_eq!(one("index"), format!("index~{:08x}.md", fnv1a("index")));
        assert_eq!(one("a::Index"), format!("a/Index~{:08x}.md", fnv1a("a::Index")));
        let twice = paths(&[Some("g"), Some("g")]);
        assert_eq!(twice.len(), 2);
        assert_ne!(twice[0], twice[1]);
    }

    #[test]
    fn long_names_are_cut() {
        let long = "x".repeat(100);
        let path = one(&long);
        assert_eq!(path, format!("{}~{:08x}.md", "x".repeat(48), fnv1a(&long)));
        let deep = vec!["m".repeat(50); 8].join("::");
        let path = one(&deep);
        assert!(path.len() <= MAX_PATH);
        assert!(path.ends_with(&format!("~{:08x}.md", fnv1a(&deep))));
    }

    #[test]
    fn index_comes_first_and_functions_without_a_name_last() {
        let files = export(&image(&[None, Some("b"), Some("a|<T>")]), &Lines::default(), &Types::default(), false);
        let paths: Vec<&str> = files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, ["index.md", "a_.md", "b.md", "0x0.md"]);
        assert!(files[0].text.starts_with("3 functions\n"));
        assert!(files[0].text.contains("| [`a\\|<T>`](a_.md) | 1 | 0 |  |\n"));
        assert!(files[2].text.starts_with("# `b`\n\n1 byte, 1 instruction, 0 loops\n\n## Code\n\n```asm\n"));
        assert!(!files[2].text.contains("## Outline"));
    }

    #[test]
    fn an_outline_is_for_loops_and_for_twenty_instructions() {
        let nops = |count: usize| {
            let mut code = vec![0x90; count - 1];
            code.push(0xc3);
            code
        };
        // `dec eax; jnz` back to it; `ret`.
        let looped: &[u8] = &[0xff, 0xc8, 0x75, 0xfc, 0xc3];
        let (short, long) = (nops(19), nops(20));
        let files = export(
            &image_of(&[("long", &long), ("looped", looped), ("short", &short)]),
            &Lines::default(),
            &Types::default(),
            false,
        );
        let outline: Vec<(&str, bool)> =
            files.iter().skip(1).map(|f| (f.path.as_str(), f.text.contains("## Outline"))).collect();
        assert_eq!(outline, [("looped.md", true), ("long.md", true), ("short.md", false)]);
    }

    #[test]
    fn functions_with_more_work_in_loops_come_first() {
        let small: &[u8] = &[0xff, 0xc8, 0x75, 0xfc, 0xc3];
        // `inc ecx` too.
        let large: &[u8] = &[0xff, 0xc1, 0xff, 0xc8, 0x75, 0xfa, 0xc3];
        let image = image_of(&[("d", &[0xc3]), ("b", small), ("c", large), ("a", &[0xc3])]);
        let files = export(&image, &Lines::default(), &Types::default(), false);
        let paths: Vec<&str> = files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, ["index.md", "c.md", "b.md", "a.md", "d.md"]);
        assert!(files[0].text.find("(c.md)").unwrap() < files[0].text.find("(b.md)").unwrap());
    }

    #[test]
    fn with_lines_only_functions_of_the_user_are_written() {
        let code: &[u8] = &[0x90, 0x90, 0xc3];
        let image = image_of(&[("kernel", code), ("core::f", code), ("core::g", code), ("memcpy", code)]);
        let lines = Lines {
            files: vec!["src\\lib.rs".to_owned(), "/rustc/abc\\library\\core\\src\\a.rs".to_owned()],
            ranges: vec![
                range(0x1000, 0x1001, &[(1, 900), (0, 40)]),
                range(0x1001, 0x1003, &[(0, 12)]),
                range(0x1003, 0x1006, &[(1, 5)]),
                // A file that is not in the list, and nothing at all for `memcpy`.
                range(0x1006, 0x1009, &[(7, 5)]),
            ],
            functions: Vec::new(),
        };
        let files = export(&image, &lines, &Types::default(), false);
        let paths: Vec<&str> = files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, ["index.md", "kernel.md"]);
        assert!(files[0].text.starts_with("1 function\n"));
        assert!(files[0].text.ends_with("\n## Not written: 3 functions of libraries\n\n- `core`: 2\n- no crate: 1\n"));
        assert!(files[1].text.starts_with("# `kernel`\n\n`src/lib.rs:12-40`\n\n3 bytes, 3 instructions, 0 loops\n"));
    }

    #[test]
    fn many_functions_in_folders_have_an_index_for_each_folder() {
        let mut names: Vec<String> = (0..299).map(|n| format!("a::f{n}")).collect();
        names.extend(["b::index".to_owned(), "main".to_owned()]);
        let names: Vec<Option<&str>> = names.iter().map(|n| Some(n.as_str())).collect();
        let files = export(&image(&names), &Lines::default(), &Types::default(), false);
        assert_eq!(
            files[0].text,
            "301 functions\n\n- [`a`](a/index.md): 299 functions\n- [`b`](b/index.md): 1 function\n\
             - [no crate](index~no-crate.md): 1 function\n"
        );
        let paths: Vec<&str> = files.iter().skip(1).take(3).map(|f| f.path.as_str()).collect();
        assert_eq!(paths, ["a/index.md", "b/index.md", "index~no-crate.md"]);
        assert!(files[2].text.contains(&format!("](index~{:08x}.md) |", fnv1a("b::index"))));
        assert!(files[3].text.contains("| [`main`](main.md) | 1 | 0 |  |\n"));
        assert_eq!(files.len(), 4 + 301);
    }

    #[test]
    fn an_image_without_functions_has_only_the_index() {
        let files = export(&Image::default(), &Lines::default(), &Types::default(), false);
        assert_eq!(files, [TextFile { path: INDEX.to_owned(), text: "0 functions\n".to_owned() }]);
    }

    #[test]
    fn types_and_variables_are_those_of_what_is_written() {
        let kind = |name: &str| Type { name: name.to_owned(), size: Some(8), kind: TypeKind::Plain };
        let fields = |of| TypeKind::Fields { word: "struct", fields: vec![Field::new("at".to_owned(), 0, Some(of))] };
        let list = vec![
            kind("u64"),
            Type { kind: fields(0), ..kind("app::Used") },
            Type { kind: fields(0), ..kind("app::Unused") },
        ];
        let local = Local { name: "n".to_owned(), of: Some(1), parameter: true, spans: Vec::new() };
        let global = Global { of: Some(0), source: None };
        let types = Types {
            list,
            locals: [(0x1000, vec![local])].into(),
            globals: [(0x2000, global.clone()), (0x2008, global)].into(),
            ..Types::default()
        };
        let mut image = image(&[Some("f")]);
        let variable = |address, name: &str| Variable { address, size: Some(8), name: name.to_owned() };
        image.variables = vec![variable(0x2000, "app::COUNT"), variable(0x2008, "core::COUNT")];
        let text = |all, path: &str| {
            let files = export(&image, &Lines::default(), &types, all);
            files.into_iter().find(|file| file.path == path).unwrap().text
        };
        assert!(text(false, "f.md").contains("## Variables\n\n```text\nparameter  n  app::Used  not kept\n```\n"));
        assert_eq!(text(false, TYPES), "app::Used  8 bytes  struct\napp::Used+0x0  at  u64\n");
        assert_eq!(text(false, GLOBALS), "0x2000  8 bytes  app::COUNT  u64\n");
        assert!(text(true, TYPES).contains("app::Unused"));
        assert!(text(true, GLOBALS).contains("core::COUNT"));
    }
}
