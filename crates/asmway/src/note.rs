//! The command that names and notes the places of a build.

use std::fs;
use std::io::ErrorKind;
use std::mem;
use std::path::Path;

use asmway_core::fields::Fields;
use asmway_core::given::{self, Edit, Spot};
use asmway_core::index::{Index, Source};
use asmway_core::show::{self, Detail};
use asmway_core::{carry, diff};

use crate::args::Args;
use crate::files::{Build, not_found, open, unread};

pub(crate) fn name(args: &Args) -> Result<String, String> {
    let wrong = || args.needs("a place, and a name, --note or --remove");
    if let Some(old) = args.value("--from") {
        return match args.plain.as_slice() {
            [file] if !args.has("--note") && !args.has("--remove") => carry(old, file),
            _ => Err("--from takes only the file of the new build beside it".to_owned()),
        };
    }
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
        if spot.slot.is_none() && !given::is_free(&index, &spot, name) {
            return Err(format!("{name} is another place already"));
        }
    }
    let path = &build.notes;
    let text = written(path)?;
    let text = given::edit(&text, &spot, &given::build_id(&build.image), &edit)
        .ok_or_else(|| format!("{} has no name and no note", spot.text))?;
    fs::write(path, text).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(format!("{}\n", spot.text))
}

/// What the file of notes has. It need not be there.
fn written(path: &Path) -> Result<String, String> {
    match fs::read_to_string(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(String::new()),
        other => other.map_err(|e| unread(path, &e)),
    }
}

fn carry(old: &str, new: &str) -> Result<String, String> {
    let (mut before, after) = (open(old)?, open(new)?);
    let mut text = written(&after.notes)?;
    // A build is often written over the one before, with the notes of both in one file.
    let own = mem::take(&mut before.image.given);
    given::apply(&mut before.image, &text);
    before.image.given.places.extend(own.places);
    before.image.given.slots.extend(own.slots);
    if before.image.given.places.is_empty() && before.image.given.slots.is_empty() {
        return Err(format!("{old} has no names and no notes"));
    }

    let carried = carry::carry((&before.image, &before.lines), (&after.image, &after.lines));
    let build = given::build_id(&after.image);
    for (spot, label) in &carried.found {
        let edit = Edit::Give { name: label.name.clone(), note: label.note.clone() };
        text = given::edit(&text, spot, &build, &edit).unwrap_or(text);
    }
    if !carried.found.is_empty() {
        fs::write(&after.notes, text).map_err(|e| format!("{}: {e}", after.notes.display()))?;
    }
    let mut answer = format!("carried: {}\n", carried.found.len());
    if !carried.left.is_empty() {
        answer.push_str(&format!("not carried: {}\n", carried.left.len()));
    }
    for (label, why) in &carried.left {
        answer.push_str(&format!("  {}  {}  ({})\n", label.place, label.text(), why.text()));
    }
    Ok(answer)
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
