//! Portable PDB: metadata of its own tables, with the lines and the names of the locals.

use super::metadata::{Metadata, compressed};

const DOCUMENT: usize = 0x30;
const DEBUG: usize = 0x31;
const SCOPE: usize = 0x32;
const VARIABLE: usize = 0x33;

pub(super) struct Symbols<'a> {
    /// The GUID and the stamp that the assembly names too.
    pub(super) id: &'a [u8],
    metadata: Metadata<'a>,
}

pub(super) struct Point {
    pub(super) offset: u32,
    pub(super) document: u32,
    /// 0: hidden.
    pub(super) line: u32,
}

impl<'a> Symbols<'a> {
    pub(super) fn parse(file: &'a [u8]) -> Option<Self> {
        let metadata = Metadata::parse(file)?;
        let id = metadata.pdb.get(..20)?;
        Some(Self { id, metadata })
    }

    pub(super) fn document(&self, row: u32) -> Option<String> {
        let mut blob = self.metadata.blob(self.metadata.get(DOCUMENT, row, 0)?);
        let (&separator, rest) = blob.split_first()?;
        blob = rest;
        let mut parts = Vec::new();
        while !blob.is_empty() {
            parts.push(String::from_utf8_lossy(self.metadata.blob(compressed(&mut blob)?)).into_owned());
        }
        let separator = if separator == 0 { String::new() } else { char::from(separator).to_string() };
        Some(parts.join(&separator))
    }

    /// The sequence points of a method, by where they are in its code.
    pub(super) fn points(&self, method: u32) -> Vec<Point> {
        let mut found = Vec::new();
        // What could be read before a damaged place stays.
        let _ = self.read(method, &mut found);
        found
    }

    fn read(&self, method: u32, found: &mut Vec<Point>) -> Option<()> {
        let mut document = self.metadata.get(DEBUG, method, 0)?;
        let mut blob = self.metadata.blob(self.metadata.get(DEBUG, method, 1)?);
        compressed(&mut blob)?;
        if document == 0 {
            document = compressed(&mut blob)?;
        }
        let mut offset = 0u32;
        let mut line = None::<u32>;
        let mut first = true;
        while !blob.is_empty() {
            let step = compressed(&mut blob)?;
            if step == 0 && !first {
                document = compressed(&mut blob)?;
                continue;
            }
            first = false;
            offset = offset.checked_add(step)?;
            let lines = compressed(&mut blob)?;
            // The columns, which are not read.
            let columns = compressed(&mut blob)?;
            if lines == 0 && columns == 0 {
                found.push(Point { offset, document, line: 0 });
                continue;
            }
            let start = match line {
                None => compressed(&mut blob)?,
                Some(line) => line.checked_add_signed(signed(&mut blob)?)?,
            };
            match line {
                None => compressed(&mut blob)?,
                Some(_) => signed(&mut blob)?.cast_unsigned(),
            };
            line = Some(start);
            found.push(Point { offset, document, line: start });
        }
        Some(())
    }

    /// The name of each local that has one, by its number.
    pub(super) fn locals(&self, method: u32) -> Vec<(u32, &'a str)> {
        let get = |row, column| self.metadata.get(SCOPE, row, column);
        let mut found = Vec::new();
        // The scopes are sorted by their method.
        let rows = self.metadata.rows(SCOPE);
        let (mut low, mut high) = (1, rows + 1);
        while low < high {
            let middle = low + (high - low) / 2;
            if get(middle, 0).is_some_and(|of| of < method) {
                low = middle + 1;
            } else {
                high = middle;
            }
        }
        for scope in (low..=rows).take_while(|&scope| get(scope, 0) == Some(method)) {
            let first = get(scope, 2).unwrap_or(0);
            let next = get(scope + 1, 2).unwrap_or(self.metadata.rows(VARIABLE) + 1);
            for row in first..next {
                let column = |column| self.metadata.get(VARIABLE, row, column);
                if let (Some(index), Some(name)) = (column(1), column(2)) {
                    found.push((index, self.metadata.text(name)));
                }
            }
        }
        found
    }
}

/// A signed number, whose sign is in the lowest bit.
fn signed(blob: &mut &[u8]) -> Option<i32> {
    let before = blob.len();
    let number = compressed(blob)?;
    let value = (number >> 1).cast_signed();
    if number & 1 == 0 {
        return Some(value);
    }
    let bits = match before - blob.len() {
        1 => 6,
        2 => 13,
        _ => 28,
    };
    Some(value - (1 << bits))
}
