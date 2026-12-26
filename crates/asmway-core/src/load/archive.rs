//! Archives of object files: a Rust `.rlib`, a `.lib` or `.a` of C.

use object::read::archive::ArchiveFile;

use super::{Kind, LoadError, kind, object_file, object_lines, object_types};
use crate::model::{Image, LineRange, Lines};
use crate::types::Types;

/// The objects of the archive that have functions, each at addresses of its own. What is no object is left out, such as
/// the metadata of a crate or an entry of an import library.
fn objects(file: &[u8]) -> Result<Vec<(&[u8], Image)>, LoadError> {
    let damaged = |_| LoadError::Damaged("archive");
    let archive = ArchiveFile::parse(file).map_err(damaged)?;
    let mut objects: Vec<(&[u8], Image)> = Vec::new();
    let mut base = object_file::BASE;
    for member in archive.members() {
        let data = member.map_err(damaged)?.data(file).map_err(damaged)?;
        match kind(data) {
            Ok(Kind::Object) => {}
            Ok(Kind::Wasm) => return Err(LoadError::Machine),
            Ok(_) | Err(LoadError::Format) => continue,
            Err(e) => return Err(e),
        }
        let (image, after) = object_file::load(data, base)?;
        if image.functions.is_empty() {
            continue;
        }
        if objects.first().is_some_and(|(_, first)| first.arch != image.arch) {
            return Err(LoadError::Machine);
        }
        base = after.checked_next_multiple_of(object_file::BASE).ok_or(LoadError::Damaged("archive"))?;
        objects.push((data, image));
    }
    if objects.is_empty() { Err(LoadError::NoCode) } else { Ok(objects) }
}

pub(super) fn load(file: &[u8]) -> Result<Image, LoadError> {
    let mut all = Image::default();
    for (_, image) in objects(file)? {
        all.arch = image.arch;
        all.windows = image.windows;
        all.segments.extend(image.segments);
        all.functions.extend(image.functions);
        all.names.extend(image.names);
        all.thread_offsets.extend(image.thread_offsets);
        all.variables.extend(image.variables);
        all.pointers.extend(image.pointers);
    }
    Ok(all)
}

pub(super) fn lines(file: &[u8]) -> Result<Lines, LoadError> {
    let mut all = Lines::default();
    for (data, image) in objects(file)? {
        add(&mut all, object_lines(data, &image)?);
    }
    Ok(all)
}

pub(super) fn types(file: &[u8]) -> Result<Types, LoadError> {
    let mut all = Types::default();
    for (data, image) in objects(file)? {
        all.add(object_types(data, &image)?);
    }
    Ok(all)
}

/// Adds the lines of the next object, whose addresses are all higher.
fn add(all: &mut Lines, more: Lines) {
    let files = numbers(&mut all.files, more.files);
    let functions = numbers(&mut all.functions, more.functions);
    let moved = |numbers: &[usize], at: Option<usize>| at.and_then(|at| numbers.get(at).copied());
    all.ranges.extend(more.ranges.into_iter().map(|mut range: LineRange| {
        for frame in &mut range.frames {
            frame.file = moved(&files, frame.file);
            frame.function = moved(&functions, frame.function);
        }
        range
    }));
}

/// Where each of the names is in `all`, which gets those it does not have.
fn numbers(all: &mut Vec<String>, names: Vec<String>) -> Vec<usize> {
    let mut known: std::collections::HashMap<String, usize> =
        all.iter().enumerate().map(|(at, name)| (name.clone(), at)).collect();
    let mut numbers = Vec::with_capacity(names.len());
    for name in names {
        let at = *known.entry(name).or_insert_with_key(|name| {
            all.push(name.clone());
            all.len() - 1
        });
        numbers.push(at);
    }
    numbers
}

#[cfg(test)]
mod tests {
    use super::super::object_file::tests::elf_object;
    use super::*;
    use crate::model::Frame;

    fn archive(members: &[(&str, &[u8])]) -> Vec<u8> {
        let mut file = b"!<arch>\n".to_vec();
        for (name, data) in members {
            file.extend(format!("{name:<16}{:<12}{:<6}{:<6}{:<8}{:<10}`\n", 0, 0, 0, 644, data.len()).bytes());
            file.extend(*data);
            if data.len() % 2 == 1 {
                file.push(b'\n');
            }
        }
        file
    }

    #[test]
    fn the_objects_of_an_archive_stand_one_after_the_other() {
        let object = elf_object();
        let alone = object_file::load(&object, object_file::BASE).unwrap().0;
        let both = load(&archive(&[("a.o/", &object), ("lib.rmeta/", b"rust\0"), ("b.o/", &object)])).unwrap();
        assert_eq!(both.functions.len(), 2 * alone.functions.len());
        assert_eq!(both.functions[..alone.functions.len()], alone.functions);
        assert_eq!(both.names.len(), 2 * alone.names.len());
        assert!(both.segments.is_sorted_by(|a, b| a.address + a.bytes.len() as u64 <= b.address));
        assert!(both.functions.is_sorted_by(|a, b| a.address < b.address));
    }

    #[test]
    fn an_archive_without_objects_or_cut_off_is_refused() {
        assert_eq!(load(&archive(&[("lib.rmeta/", b"rust")])), Err(LoadError::NoCode));
        assert_eq!(load(&archive(&[("a.wasm/", b"\0asm")])), Err(LoadError::Machine));
        let mut cut = archive(&[("a.o/", &elf_object())]);
        cut.truncate(100);
        assert_eq!(load(&cut), Err(LoadError::Damaged("archive")));
    }

    #[test]
    fn lines_of_two_objects_share_their_names() {
        let lines = |address, file: &str| Lines {
            ranges: vec![LineRange {
                address,
                end: address + 1,
                frames: vec![Frame { file: Some(1), line: 3, function: Some(0) }],
            }],
            files: vec!["x.rs".to_owned(), file.to_owned()],
            functions: vec!["f".to_owned()],
        };
        let mut all = Lines::default();
        add(&mut all, lines(1, "a.rs"));
        add(&mut all, lines(2, "b.rs"));
        assert_eq!(
            (all.files.as_slice(), all.functions.len()),
            (["x.rs", "a.rs", "b.rs"].map(String::from).as_slice(), 1)
        );
        assert_eq!(all.ranges[1].frames, [Frame { file: Some(2), line: 3, function: Some(0) }]);
    }
}
