//! A build as a tree of files.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

use crate::model::{Body, Function, Image, Lines};
use crate::{chart, describe, diff, names, show};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextFile {
    /// With `/` between the parts, relative, and safe on Windows.
    pub path: String,
    pub text: String,
}

const INDEX: &str = "index.md";
/// Both in UTF-16 units, which is what Windows counts.
const MAX_PART: usize = 60;
const MAX_PATH: usize = 180;

/// `index.md` first, then one file for each function.
#[must_use]
pub fn export(image: &Image, lines: &Lines) -> Vec<TextFile> {
    let entries = entries(image);
    let count = entries.len();
    let mut index = format!("{}\n", plural(count, "function"));
    if count > 0 {
        index.push_str("\n| Function | Instructions | Loops | Main loop |\n|---|---:|---:|---|\n");
    }
    let mut files = Vec::new();
    for entry in entries {
        let body = diff::body(image, entry.function);
        let main = main_loop(&body).and_then(|at| body.shapes.get(at)).map(describe::shape).unwrap_or_default();
        index.push_str(&format!(
            "| [{}]({}) | {} | {} | {} |\n",
            cell(&code(&entry.title)),
            url(&entry.path),
            body.cfg.insns.len(),
            body.loops.len(),
            cell(&main),
        ));
        let text = page(image, lines, &entry, &body);
        files.push(TextFile { path: entry.path, text });
    }
    files.insert(0, TextFile { path: INDEX.to_owned(), text: index });
    files
}

fn page(image: &Image, lines: &Lines, entry: &Entry<'_>, body: &Body) -> String {
    let function = entry.function;
    let mut text = format!(
        "# {}\n\n{}, {}, {}\n",
        code(&entry.title),
        plural(usize::try_from(function.size).unwrap_or(usize::MAX), "byte"),
        plural(body.cfg.insns.len(), "instruction"),
        plural(body.loops.len(), "loop"),
    );
    section(&mut text, "Outline", "text", &show::show(image, function, body, lines, show::Detail::Outline));
    if !body.loops.is_empty() {
        section(&mut text, "Flowchart", "mermaid", &chart::chart(image, function, body));
    }
    section(&mut text, "Code", "asm", &show::show(image, function, body, lines, show::Detail::Full));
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
    let mut taken: BTreeMap<String, u32> = BTreeMap::from([(INDEX.to_owned(), 1)]);
    for function in &image.functions {
        let raw = function.name.as_deref().filter(|n| !n.is_empty());
        let offset = format!("{:#x}", function.address.wrapping_sub(image.base));
        let title = raw.map_or_else(|| offset.clone(), names::display);
        let (folders, stem) = if raw.is_some() { layout(&title) } else { (Vec::new(), offset.clone()) };
        let tag = format!("{:08x}", fnv1a(raw.unwrap_or(&offset)));
        let (plain, cut) = join(&folders, &stem, None);
        let count = taken.entry(plain.to_lowercase()).or_default();
        *count = count.saturating_add(1);
        drafts.push(Draft { function, named: raw.is_some(), title, folders, stem, tag, plain, cut });
    }

    let mut used = BTreeSet::from([INDEX.to_owned()]);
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
    use crate::model::Segment;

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
        let files = export(&image(&[None, Some("b"), Some("a|<T>")]), &Lines::default());
        let paths: Vec<&str> = files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, ["index.md", "a_.md", "b.md", "0x0.md"]);
        assert!(files[0].text.starts_with("3 functions\n"));
        assert!(files[0].text.contains("| [`a\\|<T>`](a_.md) | 1 | 0 |  |\n"));
        assert!(files[2].text.starts_with("# `b`\n\n1 byte, 1 instruction, 0 loops\n"));
        assert!(files[2].text.contains("## Outline\n\n```text\n"));
        assert!(!files[2].text.contains("## Flowchart"));
    }

    #[test]
    fn an_image_without_functions_has_only_the_index() {
        let files = export(&Image::default(), &Lines::default());
        assert_eq!(files, [TextFile { path: INDEX.to_owned(), text: "0 functions\n".to_owned() }]);
    }
}
