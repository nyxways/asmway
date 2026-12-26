//! The frame entries of `.eh_frame` in ELF files: where each starts and how long it is. Read for the unwinder of a
//! profile (`run/frames.rs`) and for the functions of a stripped file (`load/elf.rs`).

use addr2line::gimli::{BaseAddresses, CieOrFde, EhFrame, EndianSlice, LittleEndian, UnwindSection};
use object::{Object, ObjectSection};

type Section<'a> = EhFrame<EndianSlice<'a, LittleEndian>>;

/// One frame entry: the addresses it covers, and where it is in the bytes of the section.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Fde {
    pub start: u64,
    pub end: u64,
    pub offset: usize,
}

/// The bytes of `.eh_frame`, and the bases that its pointers are relative to. `None` without the section.
pub(crate) fn section<'data>(object: &object::File<'data>) -> Option<(&'data [u8], BaseAddresses)> {
    let section = object.section_by_name(".eh_frame")?;
    let mut bases = BaseAddresses::default().set_eh_frame(section.address());
    if let Some(text) = object.section_by_name(".text") {
        bases = bases.set_text(text.address());
    }
    Some((section.data().ok()?, bases))
}

/// The entries that can be read, sorted by their start. A damaged entry is left out and the next one is read.
pub(crate) fn entries(bytes: &[u8], bases: &BaseAddresses) -> Vec<Fde> {
    let section = EhFrame::new(bytes, LittleEndian);
    let mut found = Vec::new();
    let mut entries = section.entries(bases);
    while let Ok(Some(entry)) = entries.next() {
        let CieOrFde::Fde(partial) = entry else { continue };
        let Ok(entry) = partial.parse(Section::cie_from_offset) else { continue };
        let start = entry.initial_address();
        found.push(Fde { start, end: start.saturating_add(entry.len()), offset: entry.offset() });
    }
    found.sort_unstable();
    found
}
