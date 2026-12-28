//! The tables and heaps of the metadata, ECMA-335 partition II, chapters 22 to 24.

use std::collections::HashMap;

use super::{u16_at, u32_at};

pub(super) const TYPE_REF: usize = 0x01;
pub(super) const TYPE_DEF: usize = 0x02;
pub(super) const FIELD: usize = 0x04;
pub(super) const METHOD: usize = 0x06;
const PARAM: usize = 0x08;
pub(super) const MEMBER_REF: usize = 0x0a;
pub(super) const SIGNATURE: usize = 0x11;
pub(super) const TYPE_SPEC: usize = 0x1b;
const NESTED: usize = 0x29;
pub(super) const METHOD_SPEC: usize = 0x2b;
const TABLES: usize = 0x40;

#[derive(Clone, Copy)]
enum Column {
    Two,
    Four,
    Text,
    Guid,
    Blob,
    Index(usize),
    /// An index into one of the tables, which the low bits pick.
    Coded(u8, &'static [usize]),
}

const TYPE_DEF_OR_REF: Column = Column::Coded(2, &[0x02, 0x01, 0x1b]);
const METHOD_DEF_OR_REF: Column = Column::Coded(1, &[0x06, 0x0a]);
const IMPLEMENTATION: Column = Column::Coded(2, &[0x26, 0x23, 0x27]);

fn columns(table: usize) -> &'static [Column] {
    use Column::{Blob, Coded, Four, Guid, Index, Text, Two};
    match table {
        0x00 => &[Two, Text, Guid, Guid, Guid],
        0x01 => &[Coded(2, &[0x00, 0x1a, 0x23, 0x01]), Text, Text],
        0x02 => &[Four, Text, Text, TYPE_DEF_OR_REF, Index(FIELD), Index(METHOD)],
        0x03 => &[Index(FIELD)],
        0x04 => &[Two, Text, Blob],
        0x05 => &[Index(METHOD)],
        0x06 => &[Four, Two, Two, Text, Blob, Index(PARAM)],
        0x07 => &[Index(PARAM)],
        0x08 => &[Two, Two, Text],
        0x09 => &[Index(TYPE_DEF), TYPE_DEF_OR_REF],
        0x0a => &[Coded(3, &[0x02, 0x01, 0x1a, 0x06, 0x1b]), Text, Blob],
        0x0b => &[Two, Coded(2, &[0x04, 0x08, 0x17]), Blob],
        0x0c => &[
            Coded(
                5,
                &[
                    0x06, 0x04, 0x01, 0x02, 0x08, 0x09, 0x0a, 0x00, 0x0e, 0x17, 0x14, 0x11, 0x1a, 0x1b, 0x20, 0x23,
                    0x26, 0x27, 0x28, 0x2a, 0x2c, 0x2b,
                ],
            ),
            Coded(3, &[0x3f, 0x3f, 0x06, 0x0a, 0x3f]),
            Blob,
        ],
        0x0d => &[Coded(1, &[0x04, 0x08]), Blob],
        0x0e => &[Two, Coded(2, &[0x02, 0x06, 0x20]), Blob],
        0x0f => &[Two, Four, Index(TYPE_DEF)],
        0x10 => &[Four, Index(FIELD)],
        0x11 => &[Blob],
        0x12 => &[Index(TYPE_DEF), Index(0x14)],
        0x13 => &[Index(0x14)],
        0x14 => &[Two, Text, TYPE_DEF_OR_REF],
        0x15 => &[Index(TYPE_DEF), Index(0x17)],
        0x16 => &[Index(0x17)],
        0x17 => &[Two, Text, Blob],
        0x18 => &[Two, Index(METHOD), Coded(1, &[0x14, 0x17])],
        0x19 => &[Index(TYPE_DEF), METHOD_DEF_OR_REF, METHOD_DEF_OR_REF],
        0x1a => &[Text],
        0x1b => &[Blob],
        0x1c => &[Two, Coded(1, &[0x04, 0x06]), Text, Index(0x1a)],
        0x1d => &[Four, Index(FIELD)],
        0x1e => &[Four, Four],
        0x1f => &[Four],
        0x20 => &[Four, Two, Two, Two, Two, Four, Blob, Text, Text],
        0x21 => &[Four],
        0x22 => &[Four, Four, Four],
        0x23 => &[Two, Two, Two, Two, Four, Blob, Text, Text, Blob],
        0x24 => &[Four, Index(0x23)],
        0x25 => &[Four, Four, Four, Index(0x23)],
        0x26 => &[Four, Text, Blob],
        0x27 => &[Four, Four, Text, Text, IMPLEMENTATION],
        0x28 => &[Four, Four, Text, IMPLEMENTATION],
        0x29 => &[Index(TYPE_DEF), Index(TYPE_DEF)],
        0x2a => &[Two, Two, Coded(1, &[0x02, 0x06]), Text],
        0x2b => &[METHOD_DEF_OR_REF, Blob],
        0x2c => &[Index(0x2a), TYPE_DEF_OR_REF],
        // The tables of a portable PDB.
        0x30 => &[Blob, Guid, Blob, Guid],
        0x31 => &[Index(0x30), Blob],
        0x32 => &[Index(METHOD), Index(0x35), Index(0x33), Index(0x34), Four, Four],
        0x33 => &[Two, Two, Text],
        0x34 => &[Text, Blob],
        0x35 => &[Index(0x35), Blob],
        0x36 => &[Index(METHOD), Index(METHOD)],
        0x37 => &[Coded(5, &[0x06]), Guid, Blob],
        _ => &[],
    }
}

/// Where a table is, how wide its rows are and where each column is in them.
#[derive(Default, Clone)]
struct Table {
    rows: u32,
    start: usize,
    width: usize,
    columns: Vec<(usize, usize)>,
}

pub(super) struct Metadata<'a> {
    stream: &'a [u8],
    tables: Vec<Table>,
    strings: &'a [u8],
    blobs: &'a [u8],
    user: &'a [u8],
    /// The stream that only a PDB has.
    pub(super) pdb: &'a [u8],
}

impl<'a> Metadata<'a> {
    pub(super) fn parse(root: &'a [u8]) -> Option<Self> {
        if !root.starts_with(b"BSJB") {
            return None;
        }
        let version = u32_at(root, 12)? as usize;
        let mut at = 16usize.checked_add(version)?;
        let streams = u16_at(root, at + 2)?;
        at += 4;
        let mut found: HashMap<&[u8], &[u8]> = HashMap::new();
        for _ in 0..streams {
            let offset = u32_at(root, at)? as usize;
            let size = u32_at(root, at + 4)? as usize;
            let name = root.get(at + 8..)?;
            let len = name.iter().position(|&byte| byte == 0)?;
            found.insert(name.get(..len)?, root.get(offset..offset.checked_add(size)?)?);
            at += 8 + (len + 1).next_multiple_of(4);
        }
        let get = |name: &str| found.get(name.as_bytes()).copied().unwrap_or_default();
        let stream = found.get(&b"#~"[..]).or_else(|| found.get(&b"#-"[..])).copied()?;
        let pdb = get("#Pdb");
        let heaps = *stream.get(6)?;
        let wide = |bit: u8| if heaps & bit != 0 { 4 } else { 2 };

        let mut tables = vec![Table::default(); TABLES];
        let valid = u64::from(u32_at(stream, 8)?) | u64::from(u32_at(stream, 12)?) << 32;
        let mut at = 24;
        for (number, table) in tables.iter_mut().enumerate() {
            if valid & 1 << number != 0 {
                table.rows = u32_at(stream, at)?;
                at += 4;
            }
        }
        if heaps & 0x40 != 0 {
            at += 4;
        }
        // A PDB counts the rows of the tables of its assembly in a stream of its own.
        let mut outside = [0u32; TABLES];
        if !pdb.is_empty() {
            let referenced = u64::from(u32_at(pdb, 24)?) | u64::from(u32_at(pdb, 28)?) << 32;
            let mut at = 32;
            for (number, rows) in outside.iter_mut().enumerate() {
                if referenced & 1 << number != 0 {
                    *rows = u32_at(pdb, at)?;
                    at += 4;
                }
            }
        }
        let rows: Vec<u32> = tables.iter().zip(outside).map(|(table, outside)| table.rows.max(outside)).collect();
        let count = |table: usize| rows.get(table).copied().unwrap_or(0);
        for (number, table) in tables.iter_mut().enumerate() {
            let mut width = 0;
            for &column in columns(number) {
                let size = match column {
                    Column::Two => 2,
                    Column::Four => 4,
                    Column::Text => wide(1),
                    Column::Guid => wide(2),
                    Column::Blob => wide(4),
                    Column::Index(of) => {
                        if count(of) < 0x1_0000 {
                            2
                        } else {
                            4
                        }
                    }
                    Column::Coded(bits, of) => {
                        let most = of.iter().map(|&of| count(of)).max().unwrap_or(0);
                        if most < 1 << (16 - bits) { 2 } else { 4 }
                    }
                };
                table.columns.push((width, size));
                width += size;
            }
            if table.rows > 0 && width == 0 {
                return None;
            }
            table.start = at;
            table.width = width;
            at = at.checked_add(width.checked_mul(table.rows as usize)?)?;
        }
        if at > stream.len() {
            return None;
        }
        Some(Self { stream, tables, strings: get("#Strings"), blobs: get("#Blob"), user: get("#US"), pdb })
    }

    pub(super) fn rows(&self, table: usize) -> u32 {
        self.tables.get(table).map_or(0, |table| table.rows)
    }

    /// A column of a row. Rows count from 1.
    pub(super) fn get(&self, table: usize, row: u32, column: usize) -> Option<u32> {
        let table = self.tables.get(table)?;
        let index = row.checked_sub(1).filter(|&index| index < table.rows)?;
        let &(offset, size) = table.columns.get(column)?;
        let at = table.start + index as usize * table.width + offset;
        if size == 2 { u16_at(self.stream, at).map(u32::from) } else { u32_at(self.stream, at) }
    }

    pub(super) fn text(&self, at: u32) -> &'a str {
        let rest = self.strings.get(at as usize..).unwrap_or_default();
        let len = rest.iter().position(|&byte| byte == 0).unwrap_or(rest.len());
        rest.get(..len).and_then(|text| std::str::from_utf8(text).ok()).unwrap_or_default()
    }

    pub(super) fn blob(&self, at: u32) -> &'a [u8] {
        let mut rest = self.blobs.get(at as usize..).unwrap_or_default();
        let len = compressed(&mut rest).unwrap_or(0) as usize;
        rest.get(..len).unwrap_or_default()
    }

    /// A string of the program, as the source has it.
    pub(super) fn user(&self, at: u32) -> String {
        let mut rest = self.user.get(at as usize..).unwrap_or_default();
        let len = compressed(&mut rest).unwrap_or(0) as usize;
        let units = rest.get(..len).unwrap_or_default().as_chunks::<2>().0.iter().map(|&unit| u16::from_le_bytes(unit));
        char::decode_utf16(units).map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER)).collect()
    }
}

/// An unsigned number of 1, 2 or 4 bytes.
pub(super) fn compressed(bytes: &mut &[u8]) -> Option<u32> {
    let first = *bytes.first()?;
    let len = match first {
        0..0x80 => 1,
        0x80..0xc0 => 2,
        _ => 4,
    };
    let (used, rest) = bytes.split_at_checked(len)?;
    *bytes = rest;
    let start = u32::from(match len {
        1 => first,
        2 => first & 0x3f,
        _ => first & 0x1f,
    });
    Some(used.iter().skip(1).fold(start, |number, &byte| number << 8 | u32::from(byte)))
}

/// A row, to read several of its columns.
#[derive(Clone, Copy)]
pub(super) struct Row<'m, 'a> {
    pub(super) metadata: &'m Metadata<'a>,
    pub(super) table: usize,
    pub(super) at: u32,
}

impl Row<'_, '_> {
    pub(super) fn get(self, column: usize) -> Option<u32> {
        self.metadata.get(self.table, self.at, column)
    }
}

/// What a signature says of a method.
pub(super) struct Signature {
    pub(super) this: bool,
    pub(super) parameters: Vec<String>,
    pub(super) returns: bool,
}

/// The names of what the tables declare and refer to.
pub(super) struct Names<'m, 'a> {
    pub(super) metadata: &'m Metadata<'a>,
    /// The type that each nested type is in.
    outer: HashMap<u32, u32>,
    /// The type of each field and of each method.
    field_types: Vec<u32>,
    method_types: Vec<u32>,
}

/// Types in types of a signature, past which it is taken for damaged.
const DEEPEST: u32 = 32;

impl<'m, 'a> Names<'m, 'a> {
    pub(super) fn new(metadata: &'m Metadata<'a>) -> Self {
        let outer = (1..=metadata.rows(NESTED))
            .filter_map(|row| Some((metadata.get(NESTED, row, 0)?, metadata.get(NESTED, row, 1)?)))
            .collect();
        // A type has the members from its first one to the first one of the next type.
        let owners = |column: usize, table: usize| {
            let mut owners = vec![0; metadata.rows(table) as usize + 1];
            for of in 1..=metadata.rows(TYPE_DEF) {
                let first = metadata.get(TYPE_DEF, of, column).unwrap_or(0);
                let next = metadata.get(TYPE_DEF, of + 1, column).unwrap_or(metadata.rows(table) + 1);
                for member in first..next {
                    if let Some(owner) = owners.get_mut(member as usize) {
                        *owner = of;
                    }
                }
            }
            owners
        };
        Self { metadata, outer, field_types: owners(4, FIELD), method_types: owners(5, METHOD) }
    }

    fn joined(&self, namespace: u32, name: u32) -> String {
        let (namespace, name) = (self.metadata.text(namespace), self.metadata.text(name));
        // `List\`1` is `List`: a reference with arguments must name what the definition names.
        let name = name.split_once('`').map_or(name, |(name, _)| name);
        if namespace.is_empty() { name.to_owned() } else { format!("{namespace}.{name}") }
    }

    pub(super) fn type_def(&self, row: u32) -> String {
        self.nested(row, 0)
    }

    fn nested(&self, row: u32, depth: u32) -> String {
        let get = |column| self.metadata.get(TYPE_DEF, row, column).unwrap_or(0);
        let own = self.joined(get(2), get(1));
        match self.outer.get(&row) {
            Some(&outer) if depth < DEEPEST => format!("{}.{own}", self.nested(outer, depth + 1)),
            _ => own,
        }
    }

    fn type_ref(&self, row: u32, depth: u32) -> String {
        let get = |column| self.metadata.get(TYPE_REF, row, column).unwrap_or(0);
        let own = self.joined(get(2), get(1));
        let scope = get(0);
        // In another type.
        if scope & 3 == 3 && depth < DEEPEST {
            return format!("{}.{own}", self.type_ref(scope >> 2, depth + 1));
        }
        own
    }

    /// A type by a token of its table and row. `arguments`: with those of a generic type.
    pub(super) fn type_of(&self, table: usize, row: u32, arguments: bool) -> String {
        match table {
            TYPE_DEF => self.type_def(row),
            TYPE_REF => self.type_ref(row, 0),
            TYPE_SPEC => {
                let mut blob = self.metadata.blob(self.metadata.get(TYPE_SPEC, row, 0).unwrap_or(0));
                let name = self.signature_type(&mut blob, 0).unwrap_or_else(|| "?".to_owned());
                match name.split_once('<') {
                    Some((plain, _)) if !arguments => plain.to_owned(),
                    _ => name,
                }
            }
            _ => "?".to_owned(),
        }
    }

    fn type_def_or_ref(&self, coded: u32, depth: u32) -> String {
        let row = coded >> 2;
        match coded & 3 {
            0 => self.type_def(row),
            1 => self.type_ref(row, 0),
            _ => {
                let mut blob = self.metadata.blob(self.metadata.get(TYPE_SPEC, row, 0).unwrap_or(0));
                self.signature_type(&mut blob, depth + 1).unwrap_or_else(|| "?".to_owned())
            }
        }
    }

    /// The next type of a signature, as C# writes it.
    pub(super) fn signature_type(&self, blob: &mut &[u8], depth: u32) -> Option<String> {
        const PLAIN: [&str; 14] = [
            "void", "bool", "char", "sbyte", "byte", "short", "ushort", "int", "uint", "long", "ulong", "float",
            "double", "string",
        ];
        if depth > DEEPEST {
            return None;
        }
        let (&element, rest) = blob.split_first()?;
        *blob = rest;
        Some(match element {
            0x01..=0x0e => (*PLAIN.get(usize::from(element) - 1)?).to_owned(),
            0x0f => format!("{}*", self.signature_type(blob, depth + 1)?),
            0x10 => format!("ref {}", self.signature_type(blob, depth + 1)?),
            0x11 | 0x12 => self.type_def_or_ref(compressed(blob)?, depth),
            0x13 => format!("T{}", compressed(blob)?),
            0x14 => {
                let of = self.signature_type(blob, depth + 1)?;
                let rank = compressed(blob)?.min(32);
                for _ in 0..2 {
                    for _ in 0..compressed(blob)? {
                        compressed(blob)?;
                    }
                }
                format!("{of}[{}]", ",".repeat(rank.saturating_sub(1) as usize))
            }
            0x15 => {
                let of = self.signature_type(blob, depth + 1)?;
                let count = compressed(blob)?;
                let arguments = (0..count).map(|_| self.signature_type(blob, depth + 1)).collect::<Option<Vec<_>>>()?;
                format!("{of}<{}>", arguments.join(","))
            }
            0x16 => "TypedReference".to_owned(),
            0x18 => "nint".to_owned(),
            0x19 => "nuint".to_owned(),
            0x1b => {
                self.method_signature_from(blob, depth + 1)?;
                "fnptr".to_owned()
            }
            0x1c => "object".to_owned(),
            0x1d => format!("{}[]", self.signature_type(blob, depth + 1)?),
            0x1e => format!("M{}", compressed(blob)?),
            // A modifier, a mark before the variable arguments, or a pinned local.
            0x1f | 0x20 => {
                compressed(blob)?;
                self.signature_type(blob, depth + 1)?
            }
            0x41 | 0x45 => self.signature_type(blob, depth + 1)?,
            _ => return None,
        })
    }

    fn method_signature_from(&self, blob: &mut &[u8], depth: u32) -> Option<Signature> {
        let (&convention, rest) = blob.split_first()?;
        *blob = rest;
        if convention & 0x10 != 0 {
            compressed(blob)?;
        }
        let count = compressed(blob)?;
        let returns = self.signature_type(blob, depth)?;
        let parameters = (0..count).map(|_| self.signature_type(blob, depth)).collect::<Option<_>>()?;
        // 0x40: `this` is among the parameters.
        let this = convention & 0x20 != 0 && convention & 0x40 == 0;
        Some(Signature { this, parameters, returns: returns != "void" })
    }

    pub(super) fn method_signature(&self, blob: u32) -> Option<Signature> {
        self.method_signature_from(&mut self.metadata.blob(blob), 0)
    }

    pub(super) fn field(&self, row: u32) -> Option<String> {
        let of = *self.field_types.get(row as usize)?;
        let name = self.metadata.text(self.metadata.get(FIELD, row, 1)?);
        Some(format!("{}.{name}", self.type_def(of)))
    }

    pub(super) fn method(&self, row: u32) -> Option<String> {
        let of = *self.method_types.get(row as usize)?;
        let name = self.metadata.text(self.metadata.get(METHOD, row, 3)?);
        let signature = self.method_signature(self.metadata.get(METHOD, row, 4)?)?;
        Some(format!("{}.{name}({})", self.type_def(of), signature.parameters.join(",")))
    }

    /// The names of the arguments of a method, `this` first where it has one.
    pub(super) fn arguments(&self, method: u32) -> Vec<String> {
        let get = |row, column| self.metadata.get(METHOD, row, column);
        let signature = get(method, 4).and_then(|blob| self.method_signature(blob));
        let Some(signature) = signature else { return Default::default() };
        let mut names: Vec<String> = (0..signature.parameters.len()).map(|at| format!("a{at}")).collect();
        let first = get(method, 5).unwrap_or(0);
        let next = get(method + 1, 5).unwrap_or(self.metadata.rows(PARAM) + 1);
        for row in first..next {
            let sequence = self.metadata.get(PARAM, row, 1).unwrap_or(0);
            let name = self.metadata.text(self.metadata.get(PARAM, row, 2).unwrap_or(0));
            // 0 is what is returned.
            if let Some(slot) = (sequence as usize).checked_sub(1).and_then(|at| names.get_mut(at))
                && !name.is_empty()
            {
                name.clone_into(slot);
            }
        }
        if signature.this {
            names.insert(0, "this".to_owned());
        }
        names
    }
}
