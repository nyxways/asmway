//! Source lines and inlined functions from a PDB, and the parts of CodeView that COFF object files share with it.
//!
//! The streams are read here: the line and inline site parsers of the `pdb` crate panic on damaged data, and it does
//! not say which stream a module is in.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use super::LoadError;
use super::msf::Container;
use crate::model::{Frame, LineRange, Lines, Ranges};

/// Inline sites nested deeper than this are left out, so that one range cannot have any number of frames.
const MAX_DEPTH: usize = 128;

const S_INLINESITE: u16 = 0x114d;
const S_INLINESITE_END: u16 = 0x114e;
const S_INLINESITE2: u16 = 0x115d;
/// `S_LPROC32`, `S_GPROC32` and their `_ID` forms.
pub(super) const PROCEDURES: [u16; 4] = [0x110f, 0x1110, 0x1146, 0x1147];

const DEBUG_S_LINES: u32 = 0xf2;
const DEBUG_S_FILECHKSMS: u32 = 0xf4;
const DEBUG_S_INLINEELINES: u32 = 0xf6;

/// `base` is the image base. That the PDB belongs to the image is checked by `pdb::functions` already.
pub(super) fn lines(debug: &[u8], base: u64) -> Result<Lines, LoadError> {
    let pdb = Container::open(debug).ok_or(LoadError::Damaged("PDB"))?;
    let dbi = pdb.stream(3, debug.len()).ok_or(LoadError::Damaged("PDB debug information"))?;
    let sections = section_starts(&pdb, &dbi, debug.len())?;
    let modules = modules(&dbi).ok_or(LoadError::Damaged("PDB modules"))?;

    // What is missing of these only takes names away.
    let names_stream = named_stream(&pdb, b"/names", debug.len()).unwrap_or_default();
    let type_stream = pdb.stream(2, debug.len()).unwrap_or_default();
    let id_stream = pdb.stream(4, debug.len()).unwrap_or_default();
    let strings = string_buffer(&names_stream).unwrap_or_default();
    let mut reader = Reader::new(strings, Records::new(&type_stream), Records::new(&id_stream), debug.len());

    let mut read = BTreeSet::new();
    let mut room = debug.len().saturating_mul(2);
    for module in modules {
        if !read.insert(module.stream) {
            continue;
        }
        let Some(bytes) = pdb.stream(module.stream, room.min(debug.len())) else { continue };
        room = room.saturating_sub(bytes.len());
        reader.module(&module, &bytes, |section, offset| {
            let start = sections.get(usize::from(section).checked_sub(1)?)?;
            base.checked_add(u64::from(start.checked_add(offset)?))
        });
    }

    Ok(reader.finish())
}

fn named_stream<'s>(pdb: &Container<'s>, name: &[u8], limit: usize) -> Option<Cow<'s, [u8]>> {
    let info = pdb.stream(1, limit)?;
    let mut bytes = Bytes(&info);
    // Version, signature, age and GUID.
    bytes.take(28)?;
    let size = bytes.size()?;
    let buffer = bytes.take(size)?;
    let count = bytes.u32()?;
    // The capacity of the hash table, then its sets of present and of deleted slots.
    bytes.u32()?;
    for _ in 0..2 {
        let words = bytes.size()?;
        bytes.take(words.checked_mul(4)?)?;
    }
    for _ in 0..count {
        let at = bytes.size()?;
        let number = bytes.u32()?;
        if buffer.get(at..).and_then(|rest| Bytes(rest).cstr()) == Some(name) {
            return pdb.stream(u16::try_from(number).ok()?, limit);
        }
    }
    None
}

/// The buffer of the `/names` stream.
fn string_buffer(stream: &[u8]) -> Option<&[u8]> {
    let mut bytes = Bytes(stream);
    if bytes.u32()? != 0xeffe_effe {
        return None;
    }
    bytes.u32()?;
    let size = bytes.size()?;
    bytes.take(size)
}

/// The address of each section, relative to the image base.
pub(super) fn section_starts(pdb: &Container<'_>, dbi: &[u8], limit: usize) -> Result<Vec<u32>, LoadError> {
    const DAMAGED: LoadError = LoadError::Damaged("PDB section headers");
    let field = |at: usize| dbi.get(at..).and_then(|rest| Bytes(rest).u32());
    // The sizes of the parts between the 64 bytes of the header and the debug header, in the header's order.
    let before =
        [24, 28, 32, 36, 40, 52].into_iter().try_fold(0u32, |sum, at| sum.checked_add(field(at)?)).ok_or(DAMAGED)?;
    let debug_header = usize::try_from(before)
        .ok()
        .and_then(|before| dbi.get(before.checked_add(64)?..))
        .and_then(|rest| rest.get(..usize::try_from(field(48)?).ok()?))
        .ok_or(DAMAGED)?;
    // The eleventh stream number is there when a tool moved the code after linking.
    if debug_header.get(20..22).is_some_and(|index| index != [0xff, 0xff]) {
        return Err(LoadError::Damaged("PDB of an image that was rearranged after linking"));
    }
    let number = debug_header.get(10..).and_then(|rest| Bytes(rest).u16()).ok_or(DAMAGED)?;
    let headers = pdb.stream(number, limit).ok_or(DAMAGED)?;
    headers.chunks(40).map(|header| header.get(12..).and_then(|rest| Bytes(rest).u32()).ok_or(DAMAGED)).collect()
}

/// Where the parts of a module are.
pub(super) struct Module {
    pub(super) stream: u16,
    pub(super) symbols: usize,
    old_lines: usize,
    lines: usize,
}

pub(super) fn modules(dbi: &[u8]) -> Option<Vec<Module>> {
    let size = dbi.get(24..).and_then(|rest| Bytes(rest).size())?;
    let list = dbi.get(64..)?.get(..size)?;
    let mut bytes = Bytes(list);
    let mut modules = Vec::new();
    while !bytes.0.is_empty() {
        let mut header = Bytes(bytes.take(64)?);
        header.take(34)?;
        let (stream, symbols, old_lines, lines) = (header.u16()?, header.size()?, header.size()?, header.size()?);
        // The names of the module and of its object file, padded to 4.
        bytes.cstr()?;
        bytes.cstr()?;
        let used = list.len() - bytes.0.len();
        bytes.take((used.next_multiple_of(4) - used).min(bytes.0.len()))?;
        modules.push(Module { stream, symbols, old_lines, lines });
    }
    Some(modules)
}

/// Little-endian values from the front of a slice.
pub(super) struct Bytes<'a>(pub(super) &'a [u8]);

impl<'a> Bytes<'a> {
    pub(super) fn take(&mut self, len: usize) -> Option<&'a [u8]> {
        let (front, rest) = self.0.split_at_checked(len)?;
        self.0 = rest;
        Some(front)
    }

    fn array<const N: usize>(&mut self) -> Option<[u8; N]> {
        let (front, rest) = self.0.split_first_chunk::<N>()?;
        self.0 = rest;
        Some(*front)
    }

    pub(super) fn u8(&mut self) -> Option<u8> {
        self.array().map(u8::from_le_bytes)
    }

    pub(super) fn u16(&mut self) -> Option<u16> {
        self.array().map(u16::from_le_bytes)
    }

    pub(super) fn u32(&mut self) -> Option<u32> {
        self.array().map(u32::from_le_bytes)
    }

    /// A `u32` that counts bytes or items.
    pub(super) fn size(&mut self) -> Option<usize> {
        usize::try_from(self.u32()?).ok()
    }

    /// Up to the next zero byte, which is taken too.
    pub(super) fn cstr(&mut self) -> Option<&'a [u8]> {
        let end = zero(self.0)?;
        let text = self.take(end)?;
        self.take(1)?;
        Some(text)
    }
}

/// Where the first zero byte is.
///
/// WHY: most names are longer than 32 bytes. A chunk is looked at as a whole, without a way out in the middle, so that LLVM
/// makes vectors of it.
fn zero(bytes: &[u8]) -> Option<usize> {
    const LEN: u8 = 32;
    let first = |chunk: &[u8]| {
        let place = |(at, &byte): (u8, &u8)| if byte == 0 { at } else { LEN };
        usize::from((0..LEN).zip(chunk).map(place).fold(LEN, u8::min))
    };
    let (chunks, rest) = bytes.as_chunks::<{ LEN as usize }>();
    let found = |(at, chunk): (usize, &[u8; LEN as usize])| {
        Some(at * chunk.len() + Some(first(chunk)).filter(|&at| at < chunk.len())?)
    };
    let after = bytes.len() - rest.len();
    chunks.iter().enumerate().find_map(found).or_else(|| Some(after + rest.iter().position(|&byte| byte == 0)?))
}

/// The records of the type or the ID stream, by their index.
#[derive(Default, Clone)]
pub(super) struct Records<'a> {
    pub(super) first: u32,
    /// Each from its kind on.
    pub(super) items: Vec<&'a [u8]>,
}

impl<'a> Records<'a> {
    pub(super) fn new(stream: &'a [u8]) -> Self {
        let mut records = Self::default();
        let mut head = Bytes(stream);
        let (Some(_version), Some(size), Some(first)) = (head.u32(), head.size(), head.u32()) else { return records };
        records.first = first;
        records.push_all(stream.get(size..).unwrap_or_default());
        records
    }

    /// Records without a stream header, the first of which has the index `first`.
    pub(super) fn numbered(first: u32, records: &'a [u8]) -> Self {
        let mut numbered = Self { first, items: Vec::new() };
        numbered.push_all(records);
        numbered
    }

    fn push_all(&mut self, records: &'a [u8]) {
        let mut bytes = Bytes(records);
        while let Some(record) = bytes.u16().and_then(|len| bytes.take(usize::from(len))) {
            self.items.push(record);
        }
    }

    pub(super) fn get(&self, index: u32) -> Option<&'a [u8]> {
        self.items.get(usize::try_from(index.checked_sub(self.first)?).ok()?).copied()
    }
}

/// The name of a class, structure, union or enumeration.
pub(super) fn type_name(record: &[u8]) -> Option<&[u8]> {
    let mut bytes = Bytes(record);
    let kind = bytes.u16()?;
    // Up to the size, which classes and unions have before the name.
    let (skip, sized) = match kind {
        0x1504 | 0x1505 | 0x1519 => (16, true),
        0x1506 => (8, true),
        0x1507 => (12, false),
        _ => return None,
    };
    bytes.take(skip)?;
    if sized {
        let more = match bytes.u16()? {
            0..0x8000 => 0,
            0x8000 => 1,
            0x8001 | 0x8002 => 2,
            0x8003 | 0x8004 => 4,
            0x8009 | 0x800a => 8,
            _ => return None,
        };
        bytes.take(more)?;
    }
    bytes.cstr()
}

/// What finds the record in full of a type that is only named somewhere: the name that no other type has, where the record
/// has one after its own.
pub(super) fn type_key(record: &[u8]) -> Option<&[u8]> {
    let name = type_name(record)?;
    // Of classes, unions and enumerations alike, after the kind and the number of parts.
    let has_unique =
        record.get(4..).and_then(|rest| Bytes(rest).u16()).is_some_and(|properties| properties & 0x200 != 0);
    let start = name.as_ptr().addr().checked_sub(record.as_ptr().addr())?;
    let after = record.get(start.checked_add(name.len())?.checked_add(1)?..)?;
    if has_unique { Bytes(after).cstr().or(Some(name)) } else { Some(name) }
}

/// `scope::name` of a function in the ID stream.
fn function_name(ids: &Records<'_>, types: &Records<'_>, index: u32) -> Option<String> {
    let mut bytes = Bytes(ids.get(index)?);
    let kind = bytes.u16()?;
    let parent = bytes.u32()?;
    bytes.u32()?;
    let name = String::from_utf8_lossy(bytes.cstr()?);
    let scope = match kind {
        // LF_FUNC_ID: the scope is an LF_STRING_ID, or 0.
        0x1601 => ids.get(parent).and_then(|record| {
            let mut bytes = Bytes(record);
            (bytes.u16()? == 0x1605).then_some(())?;
            bytes.u32()?;
            bytes.cstr()
        }),
        // LF_MFUNC_ID.
        0x1602 => types.get(parent).and_then(type_name),
        _ => return None,
    };
    Some(match scope.filter(|scope| !scope.is_empty()) {
        Some(scope) => format!("{}::{name}", String::from_utf8_lossy(scope)),
        None => name.into_owned(),
    })
}

/// Strings, each once, by numbers in the order that they came in.
#[derive(Default)]
struct Names(HashMap<String, usize>);

impl Names {
    fn add(&mut self, name: Cow<'_, str>) -> usize {
        if let Some(&id) = self.0.get(&*name) {
            return id;
        }
        let id = self.0.len();
        self.0.insert(name.into_owned(), id);
        id
    }

    fn list(self) -> Vec<String> {
        let mut list = vec![String::new(); self.0.len()];
        for (name, id) in self.0 {
            if let Some(slot) = list.get_mut(id) {
                *slot = name;
            }
        }
        list
    }
}

/// A procedure or a function inlined into it. The procedure is the first one of its list, and a parent is before
/// its children.
struct Site {
    parent: usize,
    depth: usize,
    function: Option<usize>,
}

/// Code of one site, as offsets into the procedure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Row {
    start: u32,
    end: u32,
    site: usize,
    file: Option<usize>,
    line: u32,
}

/// A row of the line table of a module.
#[derive(Clone, Copy)]
struct TableRow {
    section: u16,
    start: u32,
    end: u32,
    file: u32,
    line: u32,
}

pub(super) struct Procedure<'a> {
    pub(super) section: u16,
    pub(super) offset: u32,
    pub(super) len: u32,
    name: &'a [u8],
    inlined: Vec<Inlined<'a>>,
}

struct Inlined<'a> {
    /// 0 is the procedure, n the n-th of the list.
    parent: usize,
    depth: usize,
    inlinee: u32,
    annotations: &'a [u8],
}

/// The procedures of a symbol stream and what is inlined into each. A damaged record ends the list.
pub(super) fn procedures(symbols: &[u8]) -> Vec<Procedure<'_>> {
    let mut procedures: Vec<Procedure<'_>> = Vec::new();
    // The inline sites that are open. `None`: left out.
    let mut open: Vec<Option<usize>> = Vec::new();
    // Whether the last procedure record could be read, so that its sites are not given to the one before.
    let mut inside = false;
    let mut bytes = Bytes(symbols);
    while let Some(record) = bytes.u16().and_then(|len| bytes.take(usize::from(len))) {
        let mut record = Bytes(record);
        let Some(kind) = record.u16() else { break };
        if PROCEDURES.contains(&kind) {
            open.clear();
            let read = procedure(record);
            inside = read.is_some();
            procedures.extend(read);
        } else if kind == S_INLINESITE || kind == S_INLINESITE2 {
            let Some(procedure) = procedures.last_mut().filter(|_| inside) else { continue };
            let parent = open.last().copied().unwrap_or(Some(0));
            let site = parent.and_then(|parent| {
                let depth = match parent.checked_sub(1) {
                    Some(at) => procedure.inlined.get(at)?.depth + 1,
                    None => 1,
                };
                // Parent and end of the scope.
                record.take(8)?;
                let inlinee = record.u32()?;
                if kind == S_INLINESITE2 {
                    record.u32()?;
                }
                (depth <= MAX_DEPTH).then_some(Inlined { parent, depth, inlinee, annotations: record.0 })
            });
            open.push(site.map(|site| {
                procedure.inlined.push(site);
                procedure.inlined.len()
            }));
        } else if kind == S_INLINESITE_END {
            open.pop();
        }
    }
    procedures
}

pub(super) fn procedure(mut record: Bytes<'_>) -> Option<Procedure<'_>> {
    // Parent, end and next.
    record.take(12)?;
    let len = record.u32()?;
    // Start and end of the debuggable part, and the type.
    record.take(12)?;
    let offset = record.u32()?;
    let section = record.u16()?;
    record.u8()?;
    let name = record.cstr()?;
    Some(Procedure { section, offset, len, name, inlined: Vec::new() })
}

/// The kinds and contents of the C13 subsections. A damaged one ends the list.
pub(super) fn subsections(data: &[u8]) -> impl Iterator<Item = (u32, &[u8])> {
    let mut bytes = Bytes(data);
    std::iter::from_fn(move || {
        let kind = bytes.u32()?;
        let len = bytes.size()?;
        let content = bytes.take(len)?;
        bytes.take((len.next_multiple_of(4) - len).min(bytes.0.len()))?;
        Some((kind, content))
    })
}

/// 0 for the two numbers that tell a debugger to pass over code.
fn real_line(line: u32) -> u32 {
    if line == 0xfeefee || line == 0xf00f00 { 0 } else { line }
}

/// The rows of one lines subsection: each runs to the next one, the last to the end of the code of the subsection.
fn line_table(data: &[u8], table: &mut Vec<TableRow>) {
    let mut bytes = Bytes(data);
    let (Some(offset), Some(section), Some(_flags), Some(size)) = (bytes.u32(), bytes.u16(), bytes.u16(), bytes.u32())
    else {
        return;
    };
    let end = offset.saturating_add(size);
    let first = table.len();
    while let (Some(file), Some(count), Some(block)) = (bytes.u32(), bytes.size(), bytes.size()) {
        // The size counts these 12 bytes and the columns after the lines.
        let Some(content) = block.checked_sub(12).and_then(|len| bytes.take(len)) else { break };
        let mut entries = Bytes(content);
        for _ in 0..count {
            let (Some(at), Some(flags)) = (entries.u32(), entries.u32()) else { break };
            let start = offset.saturating_add(at);
            table.push(TableRow { section, start, end, file, line: real_line(flags & 0x00ff_ffff) });
        }
    }
    let Some(added) = table.get_mut(first..) else { return };
    added.sort_by_key(|row| row.start);
    let mut next = end;
    for row in added.iter_mut().rev() {
        row.end = next.min(end);
        next = row.start;
    }
}

/// The file and first line of each inlined function of a module.
fn inlinee_lines(data: &[u8], lines: &mut BTreeMap<u32, (u32, u32)>) {
    let mut bytes = Bytes(data);
    let Some(signature) = bytes.u32() else { return };
    while let (Some(inlinee), Some(file), Some(line)) = (bytes.u32(), bytes.u32(), bytes.u32()) {
        lines.insert(inlinee, (file, line));
        // With signature 1, more files follow each entry.
        if signature == 1 && bytes.size().and_then(|count| bytes.take(count.checked_mul(4)?)).is_none() {
            break;
        }
    }
}

/// A number in the packed form of the binary annotations.
fn packed(bytes: &mut Bytes<'_>) -> Option<u32> {
    let first = u32::from(bytes.u8()?);
    if first & 0x80 == 0 {
        Some(first)
    } else if first & 0xc0 == 0x80 {
        Some((first & 0x3f) << 8 | u32::from(bytes.u8()?))
    } else if first & 0xe0 == 0xc0 {
        let [a, b, c] = bytes.array()?;
        Some((first & 0x1f) << 24 | u32::from_be_bytes([0, a, b, c]))
    } else {
        None
    }
}

fn signed(value: u32) -> i64 {
    let magnitude = i64::from(value >> 1);
    if value & 1 == 0 { magnitude } else { -magnitude }
}

/// Code of one inline site as its annotations tell it. `file` is a file of the module, not of the result.
#[derive(Debug, PartialEq, Eq)]
struct Piece {
    start: u32,
    end: u32,
    file: u32,
    line: u32,
}

/// The pieces of an inline site, clipped to the `len` bytes of its procedure. Damage ends the list.
fn annotated(annotations: &[u8], file: u32, line: u32, len: u32) -> Vec<Piece> {
    let mut bytes = Bytes(annotations);
    let mut pieces = Vec::new();
    let mut push = |start: u32, end: u32, file: u32, line: i64| {
        let end = end.min(len);
        if start < end {
            let line = real_line(u32::try_from(line).unwrap_or(0));
            pieces.push(Piece { start, end, file, line });
        }
    };
    let (mut offset, mut code_base, mut file, mut line) = (0u32, 0u32, file, i64::from(line));
    // The piece whose end is not known yet: start, length, file, line.
    let mut pending: Option<(u32, Option<u32>, u32, i64)> = None;
    while let Some(operation) = packed(&mut bytes) {
        // 0 is the padding at the end.
        if operation == 0 {
            break;
        }
        let Some(operand) = packed(&mut bytes) else { break };
        let mut length = None;
        match operation {
            1 => offset = operand,
            2 => code_base = operand,
            3 => offset = offset.saturating_add(operand),
            4 => {
                if let Some(pending) = &mut pending {
                    pending.1.get_or_insert(operand);
                }
                offset = offset.saturating_add(operand);
            }
            5 => file = operand,
            6 => line = line.saturating_add(signed(operand)),
            // Line ends, columns and the kind of range.
            7..=10 | 13 => {}
            11 => {
                offset = offset.saturating_add(operand & 0xf);
                line = line.saturating_add(signed(operand >> 4));
            }
            12 => {
                let Some(delta) = packed(&mut bytes) else { break };
                length = Some(operand);
                offset = offset.saturating_add(delta);
            }
            _ => break,
        }
        if matches!(operation, 3 | 11 | 12) {
            let start = code_base.saturating_add(offset);
            if let Some((from, length, file, line)) = pending.replace((start, length, file, line)) {
                push(from, length.map_or(start, |length| from.saturating_add(length)), file, line);
            }
        }
    }
    if let Some((from, length, file, line)) = pending {
        push(from, length.map_or(len, |length| from.saturating_add(length)), file, line);
    }
    pieces
}

/// What the work on one procedure needs, kept for the next one.
#[derive(Default)]
struct Lists {
    rows: Vec<Row>,
    cuts: Vec<u32>,
    frames: Vec<Frame>,
}

/// Cuts the code of a procedure at `address` where any site starts or ends, and gives each part the frames of the
/// innermost site that has it. The rows are those of `lists`.
fn nest(address: u64, sites: &[Site], lists: &mut Lists, budget: &mut usize, out: &mut Ranges) {
    let Lists { rows, cuts, frames } = lists;
    rows.retain(|row| row.start < row.end);
    rows.sort_by_key(|row| row.start);
    cuts.clear();
    cuts.extend(rows.iter().flat_map(|row| [row.start, row.end]));
    cuts.sort_unstable();
    cuts.dedup();
    let mut rows = rows.iter().copied().peekable();
    // By depth and site: the row that is running.
    let mut running: BTreeMap<(usize, usize), Row> = BTreeMap::new();
    let mut ends: BTreeSet<(u32, usize, usize)> = BTreeSet::new();
    for (&from, &to) in cuts.iter().zip(cuts.iter().skip(1)) {
        while let Some(&(end, depth, site)) = ends.first()
            && end <= from
        {
            ends.pop_first();
            if running.get(&(depth, site)).is_some_and(|row| row.end == end) {
                running.remove(&(depth, site));
            }
        }
        while let Some(row) = rows.next_if(|row| row.start <= from) {
            let Some(site) = sites.get(row.site) else { continue };
            ends.insert((row.end, site.depth, row.site));
            running.insert((site.depth, row.site), row);
        }
        let Some((&(_, innermost), _)) = running.last_key_value() else { continue };
        frames.clear();
        let mut at = innermost;
        while let Some(site) = sites.get(at) {
            let row = running.get(&(site.depth, at));
            frames.push(Frame {
                file: row.and_then(|row| row.file),
                line: row.map_or(0, |row| row.line),
                function: site.function,
            });
            if at == 0 || site.parent >= at {
                break;
            }
            at = site.parent;
        }
        let Some(left) = budget.checked_sub(frames.len()) else { return };
        *budget = left;
        let (Some(start), Some(end)) = (address.checked_add(u64::from(from)), address.checked_add(u64::from(to)))
        else {
            return;
        };
        out.push(LineRange { address: start, end, frames });
    }
}

/// What the line subsections of one module or object file say.
#[derive(Default)]
pub(super) struct C13<'a> {
    table: Vec<TableRow>,
    checksums: &'a [u8],
    /// File and first line by inlinee.
    inlinees: BTreeMap<u32, (u32, u32)>,
}

impl<'a> C13<'a> {
    /// Kinds that say nothing about lines are passed over.
    pub(super) fn add(&mut self, kind: u32, content: &'a [u8]) {
        match kind {
            DEBUG_S_LINES => line_table(content, &mut self.table),
            DEBUG_S_FILECHKSMS => self.checksums = content,
            DEBUG_S_INLINEELINES => inlinee_lines(content, &mut self.inlinees),
            _ => {}
        }
    }
}

/// What all modules share.
pub(super) struct Reader<'a> {
    strings: &'a [u8],
    types: Records<'a>,
    ids: Records<'a>,
    /// Index into `files` by offset into `strings`.
    file_at: BTreeMap<u32, Option<usize>>,
    files: Names,
    functions: Names,
    /// Index into `functions` by the number of an inlined function. Most are inlined many times.
    inlined: HashMap<u32, Option<usize>>,
    /// Addresses of the procedures read. Folded functions share one, and the first is taken.
    seen: BTreeSet<u64>,
    budget: usize,
    ranges: Ranges,
}

impl<'a> Reader<'a> {
    /// `strings` is what the file checksums name files in. `len` is the length of the debug information.
    pub(super) fn new(strings: &'a [u8], types: Records<'a>, ids: Records<'a>, len: usize) -> Self {
        Self {
            strings,
            types,
            ids,
            file_at: BTreeMap::new(),
            files: Names::default(),
            functions: Names::default(),
            inlined: HashMap::new(),
            seen: BTreeSet::new(),
            // Procedures that overlap, or name one stream many times, would otherwise multiply the work.
            budget: len.saturating_mul(4),
            ranges: Ranges::default(),
        }
    }

    pub(super) fn finish(self) -> Lines {
        Lines { ranges: self.ranges.flat(), files: self.files.list(), functions: self.functions.list() }
    }

    /// `checksums` is the subsection that a file number of the module is an offset into.
    fn file(&mut self, checksums: &[u8], number: u32) -> Option<usize> {
        let at = checksums.get(usize::try_from(number).ok()?..).and_then(|rest| Bytes(rest).u32())?;
        if let Some(&file) = self.file_at.get(&at) {
            return file;
        }
        let start = usize::try_from(at).ok()?;
        // Only the start of a string: every tail of a long one would be another copy of it.
        let starts = start == 0 || self.strings.get(start - 1) == Some(&0);
        let name = self.strings.get(start..).filter(|_| starts).and_then(|rest| Bytes(rest).cstr());
        let name = name.filter(|name| !name.is_empty());
        let file = name.map(|name| self.files.add(String::from_utf8_lossy(name)));
        self.file_at.insert(at, file);
        file
    }

    fn module(&mut self, module: &Module, stream: &[u8], address: impl Fn(u16, u32) -> Option<u64>) {
        let Some(symbols) = stream.get(..module.symbols) else { return };
        let mut symbols = Bytes(symbols);
        // The signature of CodeView 8.
        if symbols.u32() != Some(4) {
            return;
        }
        let lines = module
            .symbols
            .checked_add(module.old_lines)
            .and_then(|at| stream.get(at..))
            .and_then(|rest| rest.get(..module.lines))
            .unwrap_or_default();

        let mut c13 = C13::default();
        for (kind, content) in subsections(lines) {
            c13.add(kind, content);
        }
        self.unit(procedures(symbols.0), c13, address);
    }

    /// The procedures of one module or object file with its lines. `address` takes a section number and an offset.
    pub(super) fn unit(
        &mut self,
        procedures: Vec<Procedure<'_>>,
        c13: C13<'_>,
        address: impl Fn(u16, u32) -> Option<u64>,
    ) {
        let C13 { mut table, checksums, inlinees } = c13;
        table.sort_by_key(|row| (row.section, row.start));
        let mut lists = Lists::default();
        let mut sites = Vec::new();

        for procedure in procedures {
            let Some(at) = address(procedure.section, procedure.offset) else { continue };
            if !self.seen.insert(at) {
                continue;
            }
            let end = procedure.offset.saturating_add(procedure.len);
            let name =
                (!procedure.name.is_empty()).then(|| self.functions.add(String::from_utf8_lossy(procedure.name)));
            sites.clear();
            sites.push(Site { parent: 0, depth: 0, function: name });
            let rows = &mut lists.rows;
            rows.clear();

            // From the row that may have started before the procedure.
            let first = table
                .partition_point(|row| (row.section, row.start) <= (procedure.section, procedure.offset))
                .saturating_sub(1);
            for row in table.iter().skip(first) {
                if (row.section, row.start) >= (procedure.section, end) {
                    break;
                }
                let Some(left) = self.budget.checked_sub(1) else { return };
                self.budget = left;
                if row.section != procedure.section {
                    continue;
                }
                let start = row.start.max(procedure.offset) - procedure.offset;
                let stop = row.end.min(end).saturating_sub(procedure.offset);
                let file = self.file(checksums, row.file);
                rows.push(Row { start, end: stop, site: 0, file, line: row.line });
            }

            for inlined in &procedure.inlined {
                let function = *self.inlined.entry(inlined.inlinee).or_insert_with(|| {
                    let name = function_name(&self.ids, &self.types, inlined.inlinee)?;
                    Some(self.functions.add(name.into()))
                });
                let site = sites.len();
                sites.push(Site { parent: inlined.parent, depth: inlined.depth, function });
                // Without its first line a site still says which function the code is of.
                let first = inlinees.get(&inlined.inlinee).copied();
                let (file, line) = first.unwrap_or((u32::MAX, 0));
                for piece in annotated(inlined.annotations, file, line, procedure.len) {
                    let file = self.file(checksums, piece.file);
                    let line = if first.is_some() { piece.line } else { 0 };
                    rows.push(Row { start: piece.start, end: piece.end, site, file, line });
                }
            }

            nest(at, &sites, &mut lists, &mut self.budget, &mut self.ranges);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: usize = 4096;

    fn words(values: &[u32]) -> Vec<u8> {
        values.iter().flat_map(|v| v.to_le_bytes()).collect()
    }

    fn halves(values: &[u16]) -> Vec<u8> {
        values.iter().flat_map(|v| v.to_le_bytes()).collect()
    }

    /// A symbol or type record.
    fn record(kind: u16, payload: &[u8]) -> Vec<u8> {
        [halves(&[u16::try_from(payload.len() + 2).unwrap(), kind]), payload.to_vec()].concat()
    }

    fn subsection(kind: u32, content: &[u8]) -> Vec<u8> {
        let mut bytes = [words(&[kind, u32::try_from(content.len()).unwrap()]), content.to_vec()].concat();
        bytes.resize(bytes.len().next_multiple_of(4), 0);
        bytes
    }

    fn type_stream(records: &[Vec<u8>]) -> Vec<u8> {
        let last = 0x1000 + u32::try_from(records.len()).unwrap();
        let body = records.concat();
        [words(&[20_040_203, 20, 0x1000, last, u32::try_from(body.len()).unwrap()]), body].concat()
    }

    fn site(inlinee: u32, annotations: &[u8]) -> Vec<u8> {
        record(S_INLINESITE, &[words(&[0, 0, inlinee]), annotations.to_vec()].concat())
    }

    /// An MSF file with one page for each stream that is not empty.
    fn msf(streams: &[Vec<u8>]) -> Vec<u8> {
        let mut table = words(&[u32::try_from(streams.len()).unwrap()]);
        for stream in streams {
            table.extend(words(&[u32::try_from(stream.len()).unwrap()]));
        }
        let filled: Vec<&Vec<u8>> = streams.iter().filter(|s| !s.is_empty()).collect();
        for page in 0..filled.len() {
            table.extend(words(&[u32::try_from(page + 3).unwrap()]));
        }
        let mut header = b"Microsoft C/C++ MSF 7.00\r\n\x1a\x44\x53\0\0\0".to_vec();
        let last_page = u32::try_from(filled.len() + 2).unwrap();
        header.extend(words(&[4096, 1, last_page, u32::try_from(table.len()).unwrap(), 0, 1]));
        let pages = [header, words(&[2]), table];
        let mut file = Vec::new();
        for page in pages.iter().chain(filled) {
            assert!(page.len() <= PAGE);
            file.extend(page);
            file.resize(file.len().next_multiple_of(PAGE), 0);
        }
        file
    }

    /// `kernel::run` of 0x30 bytes at 1:0x10, with `kernel::inner` inlined and `Pair::get` inlined into that.
    fn sample() -> Vec<u8> {
        let info =
            [words(&[20_000_404, 0, 1, 0, 0, 0, 0, 7]), b"/names\0".to_vec(), words(&[1, 1, 1, 1, 0, 0, 6])].concat();
        let pair = [halves(&[0, 0]), words(&[0, 0, 0]), halves(&[8]), b"Pair\0".to_vec()].concat();
        let types = type_stream(&[record(0x1505, &pair)]);
        let ids = type_stream(&[
            record(0x1605, &[words(&[0]), b"kernel\0".to_vec()].concat()),
            record(0x1601, &[words(&[0x1000, 0]), b"inner\0".to_vec()].concat()),
            record(0x1602, &[words(&[0x1000, 0]), b"get\0".to_vec()].concat()),
        ]);
        let names = [words(&[0xeffe_effe, 1, 11]), b"\0a.rs\0b.rs\0".to_vec()].concat();

        let procedure =
            [words(&[0, 0, 0, 0x30, 0, 0, 0, 0x10]), halves(&[1]), vec![0], b"kernel::run\0".to_vec()].concat();
        let symbols = [
            words(&[4]),
            record(0x1110, &procedure),
            site(0x1001, &[11, 0x28, 4, 0x10]),
            site(0x1002, &[3, 0x0c, 4, 4]),
            record(S_INLINESITE_END, &[]),
            record(S_INLINESITE_END, &[]),
        ]
        .concat();
        let table = [words(&[0x10]), halves(&[1, 0]), words(&[0x30, 0, 3, 36, 0, 10, 8, 11, 0x20, 12])].concat();
        let c13 = [
            subsection(DEBUG_S_FILECHKSMS, &words(&[1, 0, 6, 0])),
            subsection(DEBUG_S_LINES, &table),
            subsection(DEBUG_S_INLINEELINES, &words(&[0, 0x1001, 8, 100, 0x1002, 8, 200])),
        ]
        .concat();

        let mut module = vec![0; 34];
        module.extend(halves(&[7]));
        module.extend(words(&[u32::try_from(symbols.len()).unwrap(), 0, u32::try_from(c13.len()).unwrap()]));
        module.resize(64, 0);
        module.extend(b"m\0o\0");
        let mut dbi = vec![0; 64];
        dbi.splice(24..28, words(&[u32::try_from(module.len()).unwrap()]));
        dbi.splice(48..52, words(&[22]));
        dbi.extend(module);
        dbi.extend(halves(&[0xffff, 0xffff, 0xffff, 0xffff, 0xffff, 5, 0xffff, 0xffff, 0xffff, 0xffff, 0xffff]));
        let mut section = vec![0; 40];
        section.splice(12..16, words(&[0x1000]));
        msf(&[Vec::new(), info, types, dbi, ids, section, names, [symbols, c13].concat()])
    }

    fn frame(file: usize, line: u32, function: usize) -> Frame {
        Frame { file: Some(file), line, function: Some(function) }
    }

    fn range(address: u64, end: u64, frames: &[Frame]) -> (u64, u64, Vec<Frame>) {
        (address, end, frames.to_vec())
    }

    #[test]
    fn reads_lines_and_nested_inline_sites() {
        let found = lines(&sample(), 0x1000).unwrap();
        assert_eq!(found.files, ["a.rs", "b.rs"]);
        assert_eq!(found.functions, ["kernel::run", "kernel::inner", "Pair::get"]);
        assert_eq!(
            found.ranges,
            Ranges::of([
                range(0x2010, 0x2018, &[frame(0, 10, 0)]),
                range(0x2018, 0x201c, &[frame(1, 101, 1), frame(0, 11, 0)]),
                range(0x201c, 0x2020, &[frame(1, 200, 2), frame(1, 101, 1), frame(0, 11, 0)]),
                range(0x2020, 0x2028, &[frame(1, 101, 1), frame(0, 11, 0)]),
                range(0x2028, 0x2030, &[frame(0, 11, 0)]),
                range(0x2030, 0x2040, &[frame(0, 12, 0)]),
            ])
        );
    }

    #[test]
    fn refuses_what_is_no_pdb_and_survives_cuts_and_flipped_bytes() {
        assert_eq!(lines(&[], 0), Err(LoadError::Damaged("PDB")));
        assert_eq!(lines(&[0x55; 9000], 0), Err(LoadError::Damaged("PDB")));
        let file = sample();
        for len in (0..file.len()).step_by(PAGE / 2) {
            let _ = lines(&file[..len], 0);
        }
        // Every byte of the DBI, ID and module streams and of the names.
        for page in [5, 6, 8, 9] {
            for at in (page * PAGE)..(page * PAGE + 400) {
                let mut damaged = file.clone();
                damaged[at] = 0xff;
                let _ = lines(&damaged, u64::MAX);
                let _ = lines(&damaged, 0);
            }
        }
    }

    #[test]
    fn reads_numbers_of_one_two_and_four_bytes() {
        let mut bytes = Bytes(&[0x7f, 0x81, 0x02, 0xc1, 0x02, 0x03, 0x04, 0xe0]);
        assert_eq!(packed(&mut bytes), Some(0x7f));
        assert_eq!(packed(&mut bytes), Some(0x102));
        assert_eq!(packed(&mut bytes), Some(0x0102_0304));
        assert_eq!(packed(&mut bytes), None);
    }

    fn piece(start: u32, end: u32, file: u32, line: u32) -> Piece {
        Piece { start, end, file, line }
    }

    #[test]
    fn follows_annotations_over_gaps_files_and_the_end() {
        // At 4 line 9; at 8 another file; 2 bytes, a gap, then 4 bytes at 16 + 3 that the procedure cuts.
        let annotations = [6, 3, 3, 4, 5, 8, 3, 4, 4, 2, 12, 4, 9, 0, 0];
        assert_eq!(
            annotated(&annotations, 0, 10, 0x15),
            [piece(4, 8, 0, 9), piece(8, 10, 8, 9), piece(19, 0x15, 8, 9)]
        );
        // Without a length the last one runs to the end of the procedure.
        assert_eq!(annotated(&[3, 4], 0, 0xfeefee, 16), [piece(4, 16, 0, 0)]);
        // An unknown operation and a cut off operand end the list.
        assert_eq!(annotated(&[3, 4, 63, 1], 0, 1, 16), [piece(4, 16, 0, 1)]);
        assert_eq!(annotated(&[3], 0, 1, 16), []);
    }

    #[test]
    fn joins_neighbours_and_leaves_out_overlaps() {
        let sites = [Site { parent: 0, depth: 0, function: Some(0) }];
        let row = |start, end| Row { start, end, site: 0, file: Some(0), line: 1 };
        let mut budget = 100;
        let mut out = Ranges::default();
        let mut lists = Lists { rows: vec![row(4, 8), row(0, 4), row(12, 12)], ..Lists::default() };
        nest(0x100, &sites, &mut lists, &mut budget, &mut out);
        assert_eq!(out, Ranges::of([range(0x100, 0x108, &[frame(0, 1, 0)])]));

        let first = range(0x100, 0x108, &[frame(0, 1, 0)]);
        let others = [range(0x106, 0x10c, &[frame(0, 3, 0)]), range(0x104, 0x106, &[frame(0, 2, 0)])];
        let out = Ranges::of([first].into_iter().chain(others));
        assert_eq!(
            out.flat(),
            Ranges::of([range(0x100, 0x108, &[frame(0, 1, 0)]), range(0x108, 0x10c, &[frame(0, 3, 0)])])
        );
    }

    #[test]
    fn the_first_zero_of_any_length() {
        for len in 0..100 {
            for at in 0..len {
                let mut bytes = vec![b'a'; len];
                bytes[at] = 0;
                bytes[len - 1] = 0;
                assert_eq!(zero(&bytes), Some(at), "of {len}");
            }
            assert_eq!(zero(&vec![b'a'; len]), None);
        }
    }
}
