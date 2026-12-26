//! The names and notes that the user gives places of a build, in a text file beside it.
//!
//! A line is a place, a name and a note, with two spaces or more between them, and `-` for no name. The lines under
//! `build <id>` are true for the build of that id only: an address or an offset is another place in the next build.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use crate::index::{Index, Kind, Place, Source};
use crate::model::{Body, Function, FunctionDiff, Image, Lines, Reason};
use crate::{model, names};

/// What the user gave the places of a build.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Given {
    /// By address.
    pub places: BTreeMap<u64, Label>,
    /// By the address of the function and the operand, such as `[rsp+0x20]`.
    pub slots: BTreeMap<(u64, String), Label>,
    /// The given names of functions by their display names, for where only a name is known.
    by_name: BTreeMap<String, String>,
}

/// At least one of the two.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Label {
    /// The place, as the file writes it.
    pub place: String,
    pub name: Option<String>,
    pub note: Option<String>,
}

impl Label {
    /// For the end of a line.
    #[must_use]
    pub fn text(&self) -> String {
        match (&self.name, &self.note) {
            (Some(name), Some(note)) => format!("{name}: {note}"),
            (Some(one), None) | (None, Some(one)) => one.clone(),
            (None, None) => String::new(),
        }
    }
}

impl Image {
    /// What to call the address: the name that the user gave it, or else the display name of the file, also of the
    /// variable that it is in.
    #[must_use]
    pub fn label(&self, address: u64) -> Option<String> {
        let in_variable = || {
            let last = self.variables.partition_point(|variable| variable.address <= address).checked_sub(1)?;
            let variable = self.variables.get(last)?;
            let offset = address - variable.address;
            let name = self.given_name(variable.address).unwrap_or_else(|| names::display(&variable.name));
            match offset {
                0 => Some(name),
                _ => (offset < variable.size?).then(|| format!("{name}+0x{offset:x}")),
            }
        };
        self.given_name(address).or_else(|| self.name_at(address).map(names::display)).or_else(in_variable)
    }

    /// What to call the function. `None`: it has no name.
    #[must_use]
    pub fn title(&self, function: &Function) -> Option<String> {
        self.given_name(function.address).or_else(|| function.name.as_deref().map(names::display))
    }

    /// What to call the function of this name, raw or for people.
    #[must_use]
    pub fn renamed(&self, name: &str) -> String {
        let shown = names::display(name);
        self.given.by_name.get(&shown).cloned().unwrap_or(shown)
    }

    fn given_name(&self, address: u64) -> Option<String> {
        self.given.places.get(&address)?.name.clone()
    }

    /// Puts the given names in the findings of a function. They come last: the analysis goes by the names of the file.
    pub fn label_body(&self, body: &mut Body) {
        if self.given.by_name.is_empty() && self.given.places.is_empty() {
            return;
        }
        for shape in body.shapes.iter_mut().chain([&mut body.outside]) {
            for call in &mut shape.calls {
                if let Some(name) = call.target.and_then(|at| self.given_name(at)) {
                    call.name = Some(name);
                }
            }
            for name in shape.checks.iter_mut().filter_map(|check| check.name.as_mut()) {
                self.rename(name);
            }
        }
    }

    fn rename(&self, name: &mut String) {
        if let Some(given) = self.given.by_name.get(&names::display(name)) {
            given.clone_into(name);
        }
    }
}

/// Puts the given names in the result of `diff`, those of the new build first.
pub fn label_diffs(diffs: &mut [FunctionDiff], old: &Image, new: &Image) {
    for diff in diffs {
        let of = |image: &Image, at: Option<usize>| image.given_name(image.functions.get(at?)?.address);
        diff.given = of(new, diff.pair.new).or_else(|| of(old, diff.pair.old));
        for finding in &mut diff.findings {
            if let model::Change::Call(Some(name)) = &mut finding.change {
                new.rename(name);
                old.rename(name);
            }
        }
        for Reason { old_source, new_source, .. } in &mut diff.reasons {
            for (image, sources) in [(old, old_source), (new, new_source)] {
                sources.iter_mut().filter_map(|source| source.function.as_mut()).for_each(|name| image.rename(name));
            }
        }
    }
}

/// Tells one build from another by its code.
#[must_use]
pub fn build_id(image: &Image) -> String {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for segment in image.segments.iter().filter(|segment| segment.executable) {
        for byte in segment.address.to_le_bytes().iter().chain(&segment.bytes) {
            hash = (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3);
        }
    }
    format!("{hash:016x}")
}

/// A place that a build has.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Spot {
    /// As the file writes it.
    pub text: String,
    pub address: u64,
    /// An operand in the stack frame of the function at `address`.
    pub slot: Option<String>,
    /// The function that it is in, by its address.
    pub function: Option<u64>,
    /// The next build can have something else there.
    pub bound: bool,
}

/// The one place that the text means: what `refs` takes, or a function and an operand such as `parse[rsp+0x20]`.
///
/// # Errors
/// Why it means none, or not one.
pub fn spot(index: &Index<'_>, text: &str) -> Result<Spot, String> {
    let slot = text.strip_suffix(']').and_then(|text| text.rsplit_once('[')).filter(|(_, inner)| {
        let register = inner.split(|c: char| !c.is_ascii_alphanumeric()).next();
        matches!(register, Some("rsp" | "rbp" | "sp" | "x29" | "fp"))
    });
    let sought = index.seek(slot.map_or(text, |(function, _)| function))?;
    let defined: Vec<_> = sought
        .symbols
        .iter()
        .filter_map(|&at| index.symbols.get(at))
        .flat_map(|symbol| symbol.at.iter().map(move |defined| (symbol, defined)))
        .collect();
    let (symbol, start) = match (defined.as_slice(), sought.place) {
        ([], Some(Place::Address(address))) => {
            let text = format!("0x{address:x}");
            return Ok(Spot { text, address, slot: None, function: None, bound: true });
        }
        ([], _) => return Err(format!("{text} has no address in the file")),
        ([(symbol, defined)], _) => (*symbol, defined.address),
        (several, _) => {
            let list: Vec<String> =
                several.iter().take(10).map(|(_, defined)| format!("0x{:x}", defined.address)).collect();
            return Err(format!("{text} is at {} addresses; give one:\n  {}", several.len(), list.join("\n  ")));
        }
    };
    let offset = match sought.place {
        Some(Place::Offset(offset)) => offset,
        _ => 0,
    };
    let address = start.wrapping_add(offset);
    let function = (symbol.kind == Kind::Function).then_some(start);
    if slot.is_some() && (function.is_none() || offset > 0) {
        return Err(format!("{text}: only a function has a stack frame"));
    }
    let own = symbol.raw.as_deref().map(names::display);
    // A name that several have does not find the place again.
    let own = own.filter(|name| {
        let whole = |other: &&crate::index::Symbol| other.plain.as_ref().unwrap_or(&other.name) == name;
        index.symbols.iter().filter(whole).count() == 1
    });
    let base = own.clone().unwrap_or_else(|| format!("0x{start:x}"));
    let text = match (slot, &own) {
        (Some((_, inner)), _) => format!("{base}[{inner}]"),
        (None, _) if offset == 0 => base,
        (None, None) => format!("0x{address:x}"),
        (None, Some(_)) if function.is_some() => format!("{base}@{offset:x}"),
        (None, Some(_)) => format!("{base}+0x{offset:x}"),
    };
    let bound = own.is_none() || offset > 0 || slot.is_some();
    Ok(Spot { text, address, slot: slot.map(|(_, inner)| format!("[{inner}]")), function, bound })
}

/// A line of the file.
enum Line<'a> {
    Build(&'a str),
    Label(Label),
    /// Neither a name nor a note.
    Unread(&'a str),
    /// A comment, or nothing.
    Other,
}

fn line(text: &str) -> Line<'_> {
    let text = text.trim();
    if text.is_empty() || text.starts_with('#') {
        return Line::Other;
    }
    if let Some(id) = text.strip_prefix("build ")
        && !id.trim().contains(char::is_whitespace)
    {
        return Line::Build(id.trim());
    }
    let cut = |text: &str| {
        let at = [text.find("  "), text.find('\t')].into_iter().flatten().min().unwrap_or(text.len());
        let (field, rest) = text.split_at(at);
        (field.trim().to_owned(), rest.trim().to_owned())
    };
    let (place, rest) = cut(text);
    let (name, note) = cut(&rest);
    let said = |field: String| (!field.is_empty() && field != "-").then_some(field);
    let label = Label { place, name: said(name), note: said(note) };
    if label.name.is_none() && label.note.is_none() { Line::Unread(text) } else { Line::Label(label) }
}

/// The lines that say nothing about this build.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Left {
    /// How many are of another build.
    pub other_build: usize,
    /// What is not found in the build, or is no line of the form.
    pub unknown: Vec<String>,
}

/// Reads the file and gives the build what is true for it.
pub fn apply(image: &mut Image, text: &str) -> Left {
    let (mut given, mut left) = (Given::default(), Left::default());
    let id = build_id(image);
    let lines = Lines::default();
    let index = Index::of_names(vec![Source { name: "", image, lines: &lines }]);
    let mut build = None;
    for one in text.lines() {
        let label = match line(one) {
            Line::Build(id) => {
                build = Some(id);
                continue;
            }
            Line::Other => continue,
            Line::Unread(text) => {
                left.unknown.push(text.to_owned());
                continue;
            }
            Line::Label(label) => label,
        };
        // An address of another build can be a place of this one too, so that is asked first.
        let other = build.is_some_and(|build| build != id);
        match spot(&index, &label.place) {
            Ok(spot) if spot.bound && build != Some(id.as_str()) => left.other_build += 1,
            Err(_) if other => left.other_build += 1,
            Err(_) => left.unknown.push(label.place),
            // A part of a name finds a function too, and in the next build another one.
            Ok(spot) if spot.text != label.place => left.unknown.push(label.place),
            Ok(Spot { address, slot: Some(slot), .. }) => {
                given.slots.insert((address, slot), label);
            }
            Ok(Spot { address, .. }) => {
                given.places.insert(address, label);
            }
        }
    }
    // Functions that show the same (C++ constructors C1 and C2) cannot be told apart by name: only by address.
    let mut shown: BTreeMap<String, Option<String>> = BTreeMap::new();
    for function in &image.functions {
        let Some(raw) = &function.name else { continue };
        let name = given.places.get(&function.address).and_then(|label| label.name.clone());
        shown.entry(names::display(raw)).and_modify(|named| *named = None).or_insert(name);
    }
    given.by_name.extend(shown.into_iter().filter_map(|(text, name)| name.map(|name| (text, name))));
    image.given = given;
    left
}

/// What to do with the line of a place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Edit {
    /// What is `None` stays as it is.
    Give {
        name: Option<String>,
        note: Option<String>,
    },
    Remove,
}

/// The text of the file after the edit, with every other line as it was. `None`: there was nothing to remove.
#[must_use]
pub fn edit(text: &str, spot: &Spot, build: &str, edit: &Edit) -> Option<String> {
    let mut lines: Vec<String> = Vec::new();
    let mut found: Option<(usize, Label)> = None;
    let mut under: Option<&str> = None;
    // Where the lines without a build end, and those of this one.
    let (mut free_end, mut build_end) = (None, None);
    for one in text.lines() {
        match line(one) {
            Line::Build(id) => {
                free_end.get_or_insert(lines.len());
                under = Some(id);
                if id == build {
                    build_end = Some(lines.len() + 1);
                }
            }
            Line::Label(label) if label.place == spot.text && (!spot.bound || under == Some(build)) => {
                // The last one counts, as in `apply`.
                if let Some((at, _)) = found.replace((lines.len(), label)) {
                    lines.remove(at);
                    let back = |end: &mut Option<usize>| *end = end.map(|end| if end > at { end - 1 } else { end });
                    back(&mut free_end);
                    back(&mut build_end);
                    if let Some((new, _)) = &mut found {
                        *new -= 1;
                    }
                }
            }
            _ => {}
        }
        lines.push(one.to_owned());
        if under == Some(build) && !one.trim().is_empty() {
            build_end = Some(lines.len());
        }
    }
    match edit {
        Edit::Remove => {
            lines.remove(found?.0);
        }
        Edit::Give { name, note } => {
            let (at, old) = found.map_or((None, Label::default()), |(at, label)| (Some(at), label));
            let name = name.clone().or(old.name);
            let mut line = format!("{}  {}", spot.text, name.as_deref().unwrap_or("-"));
            if let Some(note) = note.clone().or(old.note) {
                let _ = write!(line, "  {note}");
            }
            match at {
                Some(at) => {
                    if let Some(old) = lines.get_mut(at) {
                        *old = line;
                    }
                }
                None if spot.bound => match build_end {
                    Some(end) => lines.insert(end, line),
                    None => {
                        if !lines.is_empty() {
                            lines.push(String::new());
                        }
                        lines.extend([format!("build {build}"), line]);
                    }
                },
                None => {
                    let mut end = free_end.unwrap_or(lines.len());
                    while end > 0 && lines.get(end - 1).is_some_and(|line| line.trim().is_empty()) {
                        end -= 1;
                    }
                    lines.insert(end, line);
                    if free_end == Some(end) {
                        lines.insert(end + 1, String::new());
                    }
                }
            }
        }
    }
    Some(lines.join("\n") + "\n")
}

/// Why a name cannot be given: it would be read as another place, or as two words.
#[must_use]
pub fn is_name(text: &str) -> bool {
    let word = |c: char| c.is_alphanumeric() || matches!(c, '_' | '$' | '.' | ':');
    text.chars().all(word)
        && text.contains(char::is_alphabetic)
        && !text.starts_with("0x")
        && names::display(text) == text
}

/// Whether no other place of the first file has the name. Two places of one name could not be told apart.
#[must_use]
pub fn is_free(index: &Index<'_>, spot: &Spot, name: &str) -> bool {
    let of_symbol = index.symbols.iter().any(|symbol| {
        (symbol.name == name || symbol.plain.as_deref() == Some(name) || symbol.raw.as_deref() == Some(name))
            && symbol.at.iter().all(|defined| defined.address != spot.address)
    });
    let of_place = |image: &Image| {
        image.given.places.iter().any(|(at, label)| *at != spot.address && label.name.as_deref() == Some(name))
            || image.names.iter().any(|(at, raw)| *at != spot.address && names::display(raw) == name)
    };
    !of_symbol && !index.files.first().is_some_and(|file| of_place(file.image))
}

/// The labels of functions and data that the text speaks of, a line for each, so that a reader knows which names are not
/// from the file.
#[must_use]
pub fn legend(image: &Image, text: &str) -> Vec<String> {
    let in_function = |address: u64| {
        let at = image.functions.partition_point(|f| f.address < address).checked_sub(1);
        at.and_then(|at| image.functions.get(at)).is_some_and(|f| address - f.address < f.size)
    };
    let of = |(address, label): (&u64, &Label)| {
        let said = label.name.as_deref().is_some_and(|name| speaks_of(text, name)) || speaks_of(text, &label.place);
        if !said || in_function(*address) {
            return None;
        }
        let name = label.name.as_ref().map(|name| format!("{name} = ")).unwrap_or_default();
        let note = label.note.as_ref().map(|note| format!("  {note}")).unwrap_or_default();
        Some(format!("{name}{}{note}", label.place))
    };
    image.given.places.iter().filter_map(of).collect()
}

/// Whether the name stands in the text as a whole one, not as a part of a word or a path.
fn speaks_of(text: &str, name: &str) -> bool {
    let word = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
    text.match_indices(name).any(|(at, _)| {
        let before = text.get(..at).unwrap_or_default();
        let after = text.get(at + name.len()..).unwrap_or_default();
        !before.ends_with(word) && !before.ends_with("::") && !after.starts_with(word) && !after.starts_with("::")
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fields::Fields;
    use crate::index::tests::program;
    use crate::index::{definitions, references};
    use crate::show::{Detail, show, why};

    fn index<'a>(image: &'a Image, lines: &'a Lines) -> Index<'a> {
        Index::new(vec![Source { name: "app.exe", image, lines }])
    }

    fn found(image: &Image, text: &str) -> Result<Spot, String> {
        spot(&index(image, &Lines::default()), text)
    }

    /// The program with lines that are true for it.
    fn labelled(lines: &str) -> Image {
        let mut image = program();
        let text = format!("build {}\n{lines}", build_id(&image));
        assert_eq!(apply(&mut image, &text), Left::default());
        image
    }

    fn give(name: Option<&str>, note: Option<&str>) -> Edit {
        Edit::Give { name: name.map(str::to_owned), note: note.map(str::to_owned) }
    }

    #[test]
    fn places_and_whether_the_next_build_has_them() {
        let image = program();
        let of = |text| found(&image, text).map(|spot| (spot.text, spot.address, spot.bound)).unwrap();
        assert_eq!(of("parse"), ("app::parse".to_owned(), 0x40_1040, false));
        assert_eq!(of("0x401040"), ("app::parse".to_owned(), 0x40_1040, false));
        assert_eq!(of("parse+0x8"), ("app::parse@8".to_owned(), 0x40_1048, true));
        assert_eq!(of("count@8"), ("app::count+0x8".to_owned(), 0x40_9048, true));
        assert_eq!(of("0x409100"), ("0x409100".to_owned(), 0x40_9100, true));
        assert_eq!(of("parse[rsp+0x20]"), ("app::parse[rsp+0x20]".to_owned(), 0x40_1040, true));
        assert_eq!(found(&image, "parse[rsp+0x20]").unwrap().slot.as_deref(), Some("[rsp+0x20]"));
        assert_eq!(found(&image, "free"), Err("free has no address in the file".to_owned()));
        assert!(found(&image, "count[rsp+0x20]").unwrap_err().ends_with("only a function has a stack frame"));
    }

    #[test]
    fn a_name_that_two_places_have_is_no_place() {
        let mut image = program();
        image.functions[1].name = Some("same".to_owned());
        image.functions[2].name = Some("same".to_owned());
        assert_eq!(found(&image, "same").unwrap_err(), "same is at 2 addresses; give one:\n  0x401040\n  0x401080");
        // The address finds it again, and only in this build.
        let spot = found(&image, "0x401080").unwrap();
        assert_eq!((spot.text.as_str(), spot.bound), ("0x401080", true));
        assert_eq!(found(&image, "0x401088").unwrap().text, "0x401088");
        assert_eq!(found(&image, "0x401080[rsp+8]").unwrap().text, "0x401080[rsp+8]");
    }

    #[test]
    fn given_names_are_shown_and_found_beside_those_of_the_file() {
        let image = labelled(
            "app::parse  read_all  reads the table\napp::count+0x8  done\n0x409100  limit\napp::read@8  -  the limit\n",
        );
        let lines = Lines::default();
        let index = index(&image, &lines);
        let refs = |text| references(&index, &index.seek(text).unwrap(), &[], None);
        for name in ["read_all", "app::parse", "parse"] {
            assert_eq!(refs(name), "read_all: 2 references\ncall  app::main\ncall  app::main+0x5\n", "{name}");
        }
        assert_eq!(refs("done"), "app::count+0x8: 1 reference\nwrite  read_all+0xb\n");
        assert_eq!(refs("limit"), "limit: 1 reference\nread  app::read+0x8\n");
        let text = definitions(&index, &index.find("all"), &[], None);
        assert!(text.ends_with("  read_all\n"), "{text}");
        assert_eq!(legend(&image, &text), ["read_all = app::parse  reads the table"]);
        // The name of a place stays the one of the file.
        assert_eq!(spot(&index, "read_all").unwrap().text, "app::parse");
        assert_eq!(spot(&index, "read_all@b").unwrap().text, "app::parse@b");
        assert_eq!(spot(&index, "done").unwrap().text, "app::count+0x8");
        assert_eq!(spot(&index, "limit").unwrap().text, "0x409100");

        let read = &image.functions[2];
        let body = crate::diff::body(&image, read);
        let full = show(&image, read, &body, &lines, &Fields::new(), Detail::Full);
        assert!(full.contains("mov eax, [limit]"), "{full}");
        assert!(full.contains("@8  ; the limit\n"), "{full}");
        let outline = show(&image, read, &body, &lines, &Fields::new(), Detail::Outline);
        assert!(outline.contains("\n  @8  the limit\n"), "{outline}");
        assert!(why(&image, read, &body, &lines, &Fields::new(), 0x40_1088).unwrap().contains("; the limit"));
    }

    #[test]
    fn a_slot_has_its_name_beside_it() {
        // mov [rsp+0x20], rcx; ret
        let code = vec![0x48, 0x89, 0x4c, 0x24, 0x20, 0xc3];
        let mut image = Image {
            functions: vec![Function { address: 0x1000, size: 6, name: Some("f".to_owned()) }],
            segments: vec![model::Segment { address: 0x1000, bytes: code, executable: true, writable: false }],
            ..Image::default()
        };
        let text = |image: &Image| {
            let function = &image.functions[0];
            show(image, function, &crate::diff::body(image, function), &Lines::default(), &Fields::new(), Detail::Full)
        };
        let plain = text(&image);
        let lines = format!("build {}\nf[rsp+0x20]  length  in bytes", build_id(&image));
        assert_eq!(apply(&mut image, &lines), Left::default());
        let named = text(&image);
        assert!(named.contains("mov [rsp+0x20=length], rcx"), "{named}");
        assert!(named.contains("\n  [rsp+0x20]  length: in bytes\n"), "{named}");
        let column = |text: &str| text.lines().find_map(|line| line.find(" @0"));
        assert_eq!(column(&named), column(&plain));
    }

    #[test]
    fn what_another_build_or_no_build_says_is_left_out() {
        let mut image = program();
        let text = "# by hand\napp::parse  a\napp::read@8  b\nnothing  c\nparse  d\nword\n\n\
                    build 0123\napp::main  e\napp::count+0x8  f\ngone@4  g\n";
        let left = apply(&mut image, text);
        assert_eq!(left.other_build, 3);
        assert_eq!(left.unknown, ["nothing", "parse", "word"]);
        let names: Vec<_> = image.given.places.values().filter_map(|label| label.name.as_deref()).collect();
        assert_eq!(names, ["e", "a"]);
    }

    #[test]
    fn a_line_is_put_where_it_belongs() {
        let image = program();
        let set = |text: &str, place: &str, change: &Edit| edit(text, &found(&image, place).unwrap(), "b2", change);
        let one = set("", "parse", &give(Some("a"), None)).unwrap();
        assert_eq!(one, "app::parse  a\n");
        let two = set(&one, "parse@8", &give(Some("b"), Some("a note"))).unwrap();
        assert_eq!(two, "app::parse  a\n\nbuild b2\napp::parse@8  b  a note\n");
        let three = set(&two, "read", &give(None, Some("n"))).unwrap();
        assert_eq!(three, "app::parse  a\napp::read  -  n\n\nbuild b2\napp::parse@8  b  a note\n");
        // A name alone leaves the note, and the other way round.
        let four = set(&three, "parse@8", &give(Some("c"), None)).unwrap();
        assert!(four.ends_with("app::parse@8  c  a note\n"));
        assert!(set(&four, "parse", &give(None, Some("m"))).unwrap().starts_with("app::parse  a  m\n"));
        assert_eq!(set(&two, "parse@8", &Edit::Remove).unwrap(), "app::parse  a\n\nbuild b2\n");
        assert_eq!(set(&two, "main", &Edit::Remove), None);
    }

    #[test]
    fn the_lines_of_another_build_stay() {
        let image = program();
        let spot = found(&image, "parse@8").unwrap();
        let text = "# kept\n\nbuild b1\napp::parse@8  old\n\nbuild b2\napp::read@8  r\n\nbuild b3\napp::read@8  s";
        let changed = edit(text, &spot, "b2", &give(Some("new"), None)).unwrap();
        assert_eq!(
            changed,
            "# kept\n\nbuild b1\napp::parse@8  old\n\nbuild b2\napp::read@8  r\napp::parse@8  new\n\n\
             build b3\napp::read@8  s\n"
        );
        // Of two lines for one place, one is left.
        let twice = "build b2\napp::parse@8  x  n\napp::read@8  r\napp::parse@8  y\n";
        let changed = edit(twice, &spot, "b2", &give(Some("z"), None)).unwrap();
        assert_eq!(changed, "build b2\napp::read@8  r\napp::parse@8  z\n");
    }

    #[test]
    fn names_in_a_text() {
        assert!(speaks_of("call a::f\n", "a::f") && speaks_of("[f+0x8]", "f"));
        assert!(!speaks_of("a::f f::g ff f_ $f", "f"));
        assert!(is_name("a::f") && is_name("HITS.count") && is_name("높이"));
        for wrong in ["", "-", "0x10", "12", "a b", "a+0x8", "a@8", "a[1]", "#a", "_RNvC1a1f"] {
            assert!(!is_name(wrong), "{wrong}");
        }
    }

    #[test]
    fn the_analysis_does_not_see_the_names() {
        let mut image = program();
        let plain = crate::diff::body(&image, &image.functions[0]);
        apply(&mut image, "app::parse  core::panicking::panic\n");
        let mut body = crate::diff::body(&image, &image.functions[0]);
        assert_eq!(body, plain);
        image.label_body(&mut body);
        assert_eq!(body.outside.calls[0].name.as_deref(), Some("core::panicking::panic"));
        let (old, lines) = (program(), Lines::default());
        let mut diffs = crate::diff::diff((&old, &lines), (&image, &lines));
        label_diffs(&mut diffs, &old, &image);
        let of = |at: usize| diffs.iter().find(|diff| diff.pair.new == Some(at)).unwrap();
        assert_eq!((of(1).pair.old, of(1).given.as_deref()), (Some(1), Some("core::panicking::panic")));
        assert_eq!(of(0).given, None);
    }
}
