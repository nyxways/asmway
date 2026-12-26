//! The command that names and notes the places of a build.

use std::fs;
use std::io::ErrorKind;

use asmway_core::fields::Fields;
use asmway_core::given::{self, Edit, Spot};
use asmway_core::index::{Index, Source};
use asmway_core::show::{self, Detail};
use asmway_core::{diff, names};

use crate::args::Args;
use crate::files::{Build, not_found, open, unread};

pub(crate) fn name(args: &Args) -> Result<String, String> {
    let wrong = || args.needs("a place, and a name, --note or --remove");
    let (file, place, name) = match args.plain.as_slice() {
        [file] if !args.has("--note") && !args.has("--remove") => return Ok(list(&open(file)?)),
        [file, place] => (file, place, None),
        [file, place, name] => (file, place, Some(name)),
        _ => return Err(wrong()),
    };
    let edit = edit(args, name).ok_or_else(wrong)?;
    let build = open(file)?;
    let index = Index::of_names(vec![Source { name: file, image: &build.image, lines: &build.lines }]);
    let spot = given::spot(&index, place).map_err(|error| {
        if !error.starts_with("nothing has") {
            return error;
        }
        not_found(&error, place, index.symbols.iter().map(|symbol| symbol.name.as_str()), file, [&build.image])
    })?;
    if edit != Edit::Remove {
        exists(&build, &spot)?;
    }
    if let Some(name) = name {
        if !given::is_name(name) {
            return Err(format!("{name}: a name has letters, digits, _, $, . and ::"));
        }
        if spot.slot.is_none() {
            is_free(&build, &index, &spot, name)?;
        }
    }
    let path = &build.notes;
    let text = match fs::read_to_string(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => String::new(),
        other => other.map_err(|e| unread(path, &e))?,
    };
    let text = given::edit(&text, &spot, &given::build_id(&build.image), &edit)
        .ok_or_else(|| format!("{} has no name and no note", spot.text))?;
    fs::write(path, text).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(format!("{}\n", spot.text))
}

fn edit(args: &Args, name: Option<&String>) -> Option<Edit> {
    let words = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
    let note = args.value("--note").map(words).filter(|note| !note.is_empty());
    match (name, note, args.has("--remove")) {
        (None, None, true) => Some(Edit::Remove),
        (None, None, false) | (_, _, true) => None,
        (name, note, false) => Some(Edit::Give { name: name.cloned(), note }),
    }
}

/// A place inside a function has to be one that `show` can write the name at.
fn exists(build: &Build, spot: &Spot) -> Result<(), String> {
    let image = &build.image;
    let function = spot.function.and_then(|at| image.functions.iter().find(|f| f.address == at));
    let Some(function) = function else { return Ok(()) };
    if let Some(slot) = &spot.slot {
        // Without the names that the slots have already.
        let mut plain = image.clone();
        plain.given = given::Given::default();
        let text =
            show::show(&plain, function, &diff::body(&plain, function), &build.lines, &Fields::new(), Detail::Full);
        return if text.contains(slot) { Ok(()) } else { Err(format!("show --full of the function has no {slot}")) };
    }
    let starts = |at: u64| diff::body(image, function).cfg.insns.iter().any(|insn| insn.address == at);
    if spot.address == function.address || starts(spot.address) {
        Ok(())
    } else {
        Err(format!("no instruction starts at @{:x}", spot.address - function.address))
    }
}

/// Two places of one name could not be told apart.
fn is_free(build: &Build, index: &Index<'_>, spot: &Spot, name: &str) -> Result<(), String> {
    let of_symbol = index.symbols.iter().find(|symbol| {
        (symbol.name == name || symbol.plain.as_deref() == Some(name) || symbol.raw.as_deref() == Some(name))
            && symbol.at.iter().all(|defined| defined.address != spot.address)
    });
    let places = &build.image.given.places;
    let of_place = places.iter().find(|(at, label)| **at != spot.address && label.name.as_deref() == Some(name));
    let of_file = build.image.names.iter().find(|(at, raw)| **at != spot.address && names::display(raw) == name);
    if of_symbol.is_some() || of_place.is_some() || of_file.is_some() {
        return Err(format!("{name} is another place already"));
    }
    Ok(())
}

fn list(build: &Build) -> String {
    let given = &build.image.given;
    let mut text = String::new();
    for label in given.places.values().chain(given.slots.values()) {
        let name = label.name.as_ref().map(|name| format!("{name} = ")).unwrap_or_default();
        let note = label.note.as_ref().map(|note| format!("  {note}")).unwrap_or_default();
        text.push_str(&format!("{name}{}{note}\n", label.place));
    }
    if text.is_empty() { "no names and no notes\nasmway help name says how to give one\n".to_owned() } else { text }
}
