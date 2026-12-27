//! Object files before linking: COFF `.obj` and ELF `.o`.

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};

use object::{
    Architecture, FileKind, Object, ObjectKind, ObjectSection, ObjectSymbol, Relocation, RelocationFlags,
    RelocationKind, RelocationTarget, SectionFlags, SymbolKind, SymbolSection, elf, pe,
};

use super::{Known, LoadError, MAX_NAMES, adr_immediate};
use crate::model::{Arch, Image, Segment};

pub(super) const BASE: u64 = 0x1_0000;
/// Sections are at least this aligned and at least this far apart, and so are the symbols from outside.
const STEP: u64 = 16;
/// A section header can claim any size for memory that the file does not hold.
const ZERO_LIMIT: usize = 64 << 20;

/// AArch64 code reaches 128 MiB with a branch, so what is from outside follows the sections closely.
const A64_GAP: u64 = 0x10_0000;

/// The global offset table that is made for AArch64: one slot for each address that code reads through one, and a
/// descriptor for each thread local that code reaches through TLSDESC.
struct Got {
    address: u64,
    /// Where the slot of an address is.
    slots: BTreeMap<u64, u64>,
    /// Where the descriptor of a thread local is.
    descriptors: BTreeMap<u64, u64>,
    bytes: Vec<u8>,
}

impl Got {
    fn slot(&mut self, value: u64) -> u64 {
        *self.slots.entry(value).or_insert_with(|| {
            let slot = self.address.wrapping_add(self.bytes.len() as u64);
            self.bytes.extend(value.to_le_bytes());
            slot
        })
    }

    /// Two words on a multiple of 16: one page holds both. Code loads the resolver from the first and calls it, so the
    /// name of the variable must not be there, or the call would be taken to go to the variable. It is at the second.
    fn descriptor(&mut self, value: u64) -> u64 {
        *self.descriptors.entry(value).or_insert_with(|| {
            self.bytes.resize(self.bytes.len().next_multiple_of(16), 0);
            let descriptor = self.address.wrapping_add(self.bytes.len() as u64);
            self.bytes.resize(self.bytes.len() + 16, 0);
            descriptor
        })
    }
}

/// What an AArch64 relocation changes that is not a plain field of data.
#[derive(Clone, Copy)]
enum Fix {
    /// A distance in instructions, in `bits` bits from bit `at`.
    Branch { bits: u32, at: u32 },
    /// `adr`: a distance in bytes.
    Adr,
    /// `adrp`: a distance in pages.
    Page,
    /// The low 12 bits of an address, in units of `1 << scale` bytes. `None`: the load or store says the unit.
    Low { scale: Option<u32> },
    /// `adrp` of the page of a slot of the GOT.
    GotPage,
    /// The load of that slot.
    GotLow,
    /// `adrp` of the page of a TLS descriptor.
    DescriptorPage,
    /// The load of the resolver from it.
    DescriptorLoad,
    /// The `add` that makes the argument of the resolver.
    DescriptorAdd,
    /// The low 12 bits of the offset of the symbol in its section, as `Low`. Windows reaches thread locals this way.
    SectionLow { scale: Option<u32> },
    /// The 12 bits above those, in an `add` that shifts them.
    SectionHigh,
}

/// Where a section of the file is in the image.
struct Placed {
    address: u64,
    /// Into the segments.
    segment: usize,
}

/// The sections start at `base`, a multiple of 64 KiB. Also gives the first address after all that the image uses.
pub(super) fn load(file: &[u8], base: u64) -> Result<(Image, u64), LoadError> {
    if !matches!(FileKind::parse(file), Ok(FileKind::Elf32 | FileKind::Elf64 | FileKind::Coff | FileKind::CoffBig)) {
        return Err(LoadError::Format);
    }
    let object = object::File::parse(file).map_err(|_| LoadError::Damaged("object file headers"))?;
    if object.kind() != ObjectKind::Relocatable {
        return Err(LoadError::Format);
    }
    let arch = match object.architecture() {
        Architecture::X86_64 => Arch::X86_64,
        // ARM64EC has a sub-architecture.
        Architecture::Aarch64 if object.sub_architecture().is_none() => Arch::Aarch64,
        _ => return Err(LoadError::Machine),
    };

    // One limit for all, as many headers can name the same bytes of the file.
    let mut budget = file.len().saturating_add(ZERO_LIMIT);
    let mut end = base;
    let mut segments: Vec<Segment> = Vec::new();
    let mut placed = BTreeMap::new();
    for section in object.sections() {
        let Some((executable, writable)) = protection(&section) else {
            continue;
        };
        let size = usize::try_from(section.size()).unwrap_or(usize::MAX).min(budget);
        budget -= size;
        let align = section.align().clamp(STEP, 1 << 20).next_power_of_two();
        let address = end.next_multiple_of(align);
        end = address + size as u64 + STEP;
        let data = section.data().map_err(|_| LoadError::Damaged("object file section"))?;
        let mut bytes = data.get(..size.min(data.len())).unwrap_or_default().to_vec();
        bytes.resize(size, 0);
        placed.insert(section.index().0, Placed { address, segment: segments.len() });
        segments.push(Segment { address, bytes, executable, writable });
    }

    // A round address, well past the sections and still within reach of a 32-bit displacement or of a branch.
    let mut outside = match arch {
        Arch::Aarch64 => (end + A64_GAP).next_multiple_of(A64_GAP),
        _ => (end + 0x100_0000).next_multiple_of(0x1000_0000),
    };
    let mut targets = BTreeMap::new();
    let mut names = BTreeMap::new();
    let mut functions = Vec::new();
    let mut variables = Vec::new();
    let mut exported = Vec::new();
    let mut slots = BTreeSet::new();
    let mut names_left = MAX_NAMES;
    for symbol in object.symbols() {
        let name = symbol.name_bytes().ok().filter(|name| !name.is_empty());
        let name = name.map(|name| super::name(name, &mut names_left)).transpose()?;
        let section = symbol.section();
        // A weak external of COFF has no section that the object crate knows.
        let external = matches!(section, SymbolSection::Undefined | SymbolSection::Common)
            || (section == SymbolSection::Unknown && symbol.is_weak());
        let address = if external {
            let address = outside;
            outside += STEP;
            if let Some(name) = name {
                names.entry(address).or_insert(name);
            }
            address
        } else if let SymbolSection::Section(index) = section {
            let Some(place) = placed.get(&index.0) else {
                continue;
            };
            // A section of an unlinked file is at 0, so this is the offset in it.
            let address = place.address.wrapping_add(symbol.address());
            let code = segments.get(place.segment).is_some_and(|segment| segment.executable);
            if symbol.is_global() {
                exported.push(address);
            }
            if symbol.kind() == SymbolKind::Text && code {
                if let Some(name) = &name {
                    names.entry(address).or_insert_with(|| name.clone());
                }
                let size = Some(symbol.size()).filter(|&size| size != 0);
                functions.push(Known { address, size, name });
            } else if name.as_deref().is_some_and(|name| name.starts_with("__imp_")) {
                // rustc makes the slots that the linker would, for crates that import from this one.
                names.extend(name.clone().map(|name| (address, name)));
                slots.insert(address);
            } else if symbol.kind() == SymbolKind::Data && !code {
                let size = Some(symbol.size()).filter(|&size| size != 0);
                variables.push(Known { address, size, name });
            }
            address
        } else if section == SymbolSection::Absolute {
            symbol.address()
        } else {
            continue;
        };
        targets.insert(symbol.index().0, address);
    }

    // Past everything else, so that the sections stay the first segments, in the order of the file.
    let mut got = Got { address: outside, slots: BTreeMap::new(), descriptors: BTreeMap::new(), bytes: Vec::new() };
    let mut thread_offsets = BTreeMap::new();
    let mut pointers = Vec::new();
    // Any number of headers can name the same relocations.
    let mut relocations_left = file.len();
    for section in object.sections() {
        let Some(place) = placed.get(&section.index().0) else {
            continue;
        };
        let Some(segment) = segments.get_mut(place.segment) else {
            continue;
        };
        for (offset, relocation) in section.relocations() {
            relocations_left = relocations_left.checked_sub(1).ok_or(LoadError::Damaged("relocations"))?;
            let symbol = match relocation.target() {
                RelocationTarget::Symbol(index) => object.symbol_by_index(index).ok(),
                _ => None,
            };
            if arch == Arch::Aarch64 && is_thread_offset(relocation.flags()) {
                // The bytes stay: there is no number that could be written.
                if segment.executable
                    && let Some(name) = symbol.as_ref().and_then(|symbol| symbol.name_bytes().ok())
                    && !name.is_empty()
                {
                    let at = segment.address.wrapping_add(offset);
                    thread_offsets.insert(at, (super::name(name, &mut names_left)?, relocation.addend()));
                }
                continue;
            }
            let fix = a64_fix(relocation.flags()).filter(|_| arch == Arch::Aarch64);
            let target = if relocation.kind() == RelocationKind::SectionOffset
                || matches!(fix, Some(Fix::SectionLow { .. } | Fix::SectionHigh))
            {
                // A section of an unlinked file is at 0, so the address of a symbol is its offset.
                symbol.as_ref().map(|symbol| symbol.address())
            } else {
                match relocation.target() {
                    RelocationTarget::Symbol(index) => targets.get(&index.0).copied(),
                    RelocationTarget::Section(index) => placed.get(&index.0).map(|place| place.address),
                    _ => None,
                }
            };
            let Some(target) = target else {
                continue;
            };
            let Some(fix) = fix else {
                let whole = relocation.size() == 64 || (relocation.size() == 32 && segment.executable);
                if relocation.kind() == RelocationKind::Absolute && whole {
                    pointers.push(segment.address.wrapping_add(offset));
                }
                apply(segment, offset, &relocation, target);
                continue;
            };
            let mut value = target.wrapping_add_signed(relocation.addend());
            // Where the name of the symbol goes, when the code does not reach the symbol itself.
            let named = match fix {
                Fix::GotPage | Fix::GotLow => {
                    value = got.slot(value);
                    Some(value)
                }
                Fix::DescriptorPage | Fix::DescriptorLoad => {
                    value = got.descriptor(value);
                    None
                }
                Fix::DescriptorAdd => {
                    value = got.descriptor(value).wrapping_add(8);
                    Some(value)
                }
                _ => None,
            };
            // With an addend it is a place inside of what the symbol names.
            if let Some(named) = named
                && relocation.addend() == 0
                && let Entry::Vacant(slot) = names.entry(named)
                && let Some(name) = symbol.as_ref().and_then(|symbol| symbol.name_bytes().ok())
                && !name.is_empty()
            {
                slot.insert(super::name(name, &mut names_left)?);
            }
            apply_a64(segment, offset, fix, value, relocation.has_implicit_addend());
        }
    }
    let after = got.address.saturating_add(got.bytes.len() as u64);
    if !got.bytes.is_empty() {
        segments.push(Segment { address: got.address, bytes: got.bytes, executable: false, writable: false });
    }

    let functions = super::functions(&segments, &[functions]);
    let variables = super::variables(&segments, &[variables]);
    pointers.retain(|place| !slots.contains(place));
    pointers.sort_unstable();
    pointers.dedup();
    exported.sort_unstable();
    let windows = object.format() == object::BinaryFormat::Coff;
    let image = Image {
        arch,
        segments,
        functions,
        names,
        thread_offsets,
        variables,
        pointers,
        exported,
        windows,
        ..Image::default()
    };
    Ok((image, after))
}

/// (executable, writable) of a section that is in memory when the program runs. `None` for the others.
pub(super) fn protection(section: &object::Section<'_, '_>) -> Option<(bool, bool)> {
    match section.flags() {
        SectionFlags::Elf { sh_flags, .. } => sh_flags
            .contains(elf::SHF_ALLOC)
            .then(|| (sh_flags.contains(elf::SHF_EXECINSTR), sh_flags.contains(elf::SHF_WRITE))),
        SectionFlags::Coff { characteristics } => {
            let left_out = pe::IMAGE_SCN_LNK_INFO | pe::IMAGE_SCN_LNK_REMOVE | pe::IMAGE_SCN_MEM_DISCARDABLE;
            let debug = section.name_bytes().is_ok_and(|name| name.starts_with(b".debug"));
            (!characteristics.intersects(left_out) && !debug).then(|| {
                let executable = characteristics.contains(pe::IMAGE_SCN_MEM_EXECUTE);
                (executable, characteristics.contains(pe::IMAGE_SCN_MEM_WRITE))
            })
        }
        _ => None,
    }
}

/// Writes what a linker would write. A kind that is not known leaves the bytes as they are.
fn apply(segment: &mut Segment, offset: u64, relocation: &Relocation, target: u64) {
    let relative = match relocation.kind() {
        // The image base of an object file is taken to be 0.
        RelocationKind::Absolute | RelocationKind::ImageOffset | RelocationKind::SectionOffset => false,
        // A GOTPCREL instruction reads the address of the symbol from a slot of the GOT. There is no GOT here, so the
        // operand names the symbol itself: `call [rip+x]` then has the address that carries the symbol's name.
        RelocationKind::Relative | RelocationKind::PltRelative | RelocationKind::GotRelative => true,
        _ => return,
    };
    let width: usize = match relocation.size() {
        32 => 4,
        64 => 8,
        _ => return,
    };
    let Ok(start) = usize::try_from(offset) else {
        return;
    };
    let Some(field) = segment.bytes.get_mut(start..).and_then(|rest| rest.get_mut(..width)) else {
        return;
    };
    // The object crate gives the -4 to -9 of REL32 to REL32_5 as the addend and leaves COFF's own in the bytes.
    let stored = match *field {
        _ if !relocation.has_implicit_addend() => 0,
        [a, b, c, d] => i64::from(i32::from_le_bytes([a, b, c, d])),
        [a, b, c, d, e, f, g, h] => i64::from_le_bytes([a, b, c, d, e, f, g, h]),
        _ => return,
    };
    let mut value = target.wrapping_add_signed(relocation.addend().wrapping_add(stored));
    if relative {
        value = value.wrapping_sub(segment.address.wrapping_add(offset));
    }
    for (to, from) in field.iter_mut().zip(value.to_le_bytes()) {
        *to = from;
    }
}

/// The local-exec relocations of thread locals, on `add`, loads and stores.
fn is_thread_offset(flags: RelocationFlags) -> bool {
    matches!(
        flags,
        RelocationFlags::Elf {
            r_type: elf::R_AARCH64_TLSLE_ADD_TPREL_HI12
                | elf::R_AARCH64_TLSLE_ADD_TPREL_LO12
                | elf::R_AARCH64_TLSLE_ADD_TPREL_LO12_NC
                | elf::R_AARCH64_TLSLE_LDST8_TPREL_LO12
                | elf::R_AARCH64_TLSLE_LDST8_TPREL_LO12_NC
                | elf::R_AARCH64_TLSLE_LDST16_TPREL_LO12
                | elf::R_AARCH64_TLSLE_LDST16_TPREL_LO12_NC
                | elf::R_AARCH64_TLSLE_LDST32_TPREL_LO12
                | elf::R_AARCH64_TLSLE_LDST32_TPREL_LO12_NC
                | elf::R_AARCH64_TLSLE_LDST64_TPREL_LO12
                | elf::R_AARCH64_TLSLE_LDST64_TPREL_LO12_NC
                | elf::R_AARCH64_TLSLE_LDST128_TPREL_LO12
                | elf::R_AARCH64_TLSLE_LDST128_TPREL_LO12_NC
        }
    )
}

/// `None`: a field of data, or a kind that is not known.
fn a64_fix(flags: RelocationFlags) -> Option<Fix> {
    Some(match flags {
        RelocationFlags::Elf { r_type } => match r_type {
            elf::R_AARCH64_CALL26 | elf::R_AARCH64_JUMP26 => Fix::Branch { bits: 26, at: 0 },
            elf::R_AARCH64_CONDBR19 | elf::R_AARCH64_LD_PREL_LO19 => Fix::Branch { bits: 19, at: 5 },
            elf::R_AARCH64_TSTBR14 => Fix::Branch { bits: 14, at: 5 },
            elf::R_AARCH64_ADR_PREL_LO21 => Fix::Adr,
            elf::R_AARCH64_ADR_PREL_PG_HI21 | elf::R_AARCH64_ADR_PREL_PG_HI21_NC => Fix::Page,
            elf::R_AARCH64_ADD_ABS_LO12_NC | elf::R_AARCH64_LDST8_ABS_LO12_NC => Fix::Low { scale: Some(0) },
            elf::R_AARCH64_LDST16_ABS_LO12_NC => Fix::Low { scale: Some(1) },
            elf::R_AARCH64_LDST32_ABS_LO12_NC => Fix::Low { scale: Some(2) },
            elf::R_AARCH64_LDST64_ABS_LO12_NC => Fix::Low { scale: Some(3) },
            elf::R_AARCH64_LDST128_ABS_LO12_NC => Fix::Low { scale: Some(4) },
            // The slot of a thread local in the initial-exec model holds its offset from the thread pointer.
            elf::R_AARCH64_ADR_GOT_PAGE | elf::R_AARCH64_TLSIE_ADR_GOTTPREL_PAGE21 => Fix::GotPage,
            elf::R_AARCH64_LD64_GOT_LO12_NC | elf::R_AARCH64_TLSIE_LD64_GOTTPREL_LO12_NC => Fix::GotLow,
            elf::R_AARCH64_TLSDESC_ADR_PAGE21 => Fix::DescriptorPage,
            elf::R_AARCH64_TLSDESC_LD64_LO12 => Fix::DescriptorLoad,
            elf::R_AARCH64_TLSDESC_ADD_LO12 => Fix::DescriptorAdd,
            _ => return None,
        },
        RelocationFlags::Coff { typ } => match typ {
            pe::IMAGE_REL_ARM64_BRANCH26 => Fix::Branch { bits: 26, at: 0 },
            pe::IMAGE_REL_ARM64_BRANCH19 => Fix::Branch { bits: 19, at: 5 },
            pe::IMAGE_REL_ARM64_BRANCH14 => Fix::Branch { bits: 14, at: 5 },
            pe::IMAGE_REL_ARM64_REL21 => Fix::Adr,
            pe::IMAGE_REL_ARM64_PAGEBASE_REL21 => Fix::Page,
            pe::IMAGE_REL_ARM64_PAGEOFFSET_12A => Fix::Low { scale: Some(0) },
            pe::IMAGE_REL_ARM64_PAGEOFFSET_12L => Fix::Low { scale: None },
            pe::IMAGE_REL_ARM64_SECREL_LOW12A => Fix::SectionLow { scale: Some(0) },
            pe::IMAGE_REL_ARM64_SECREL_HIGH12A => Fix::SectionHigh,
            pe::IMAGE_REL_ARM64_SECREL_LOW12L => Fix::SectionLow { scale: None },
            _ => return None,
        },
        _ => return None,
    })
}

/// Writes what a linker would write into the 4 bytes at `offset`. A value that does not fit leaves them as they are.
/// `implicit`: the bytes hold an addend.
fn apply_a64(segment: &mut Segment, offset: u64, fix: Fix, value: u64, implicit: bool) {
    let place = segment.address.wrapping_add(offset);
    let Ok(start) = usize::try_from(offset) else {
        return;
    };
    let Some(field) = segment.bytes.get_mut(start..).and_then(|rest| rest.first_chunk_mut::<4>()) else {
        return;
    };
    let word = u32::from_le_bytes(*field);
    if let Some(word) = fixed(word, fix, value, place, implicit) {
        *field = word.to_le_bytes();
    }
}

/// The word at `place` with `value` in it.
fn fixed(word: u32, fix: Fix, value: u64, place: u64, implicit: bool) -> Option<u32> {
    let fits = |number: i64, bits: u32| (-(1_i64 << (bits - 1))..1_i64 << (bits - 1)).contains(&number);
    match fix {
        Fix::Branch { bits, at } => {
            let mask = ((1_u32 << bits) - 1) << at;
            let held = i64::from((((word & mask) >> at) << (32 - bits)).cast_signed() >> (32 - bits));
            let addend = if implicit { held * 4 } else { 0 };
            let distance = value.wrapping_add_signed(addend).wrapping_sub(place).cast_signed();
            let count = distance >> 2;
            (distance % 4 == 0 && fits(count, bits)).then_some(word & !mask | ((count as u32) << at) & mask)
        }
        Fix::Adr | Fix::Page | Fix::GotPage | Fix::DescriptorPage => {
            let addend = if implicit { adr_immediate(word) } else { 0 };
            let target = value.wrapping_add_signed(addend);
            let distance = if matches!(fix, Fix::Adr) {
                target.wrapping_sub(place).cast_signed()
            } else {
                (target >> 12).wrapping_sub(place >> 12).cast_signed()
            };
            let bits = distance as u32;
            fits(distance, 21).then_some(word & !0x60ff_ffe0 | (bits & 3) << 29 | ((bits >> 2) & 0x7_ffff) << 5)
        }
        Fix::Low { .. } | Fix::SectionLow { .. } | Fix::GotLow | Fix::DescriptorLoad | Fix::DescriptorAdd => {
            let scale = match fix {
                Fix::Low { scale: Some(scale) } | Fix::SectionLow { scale: Some(scale) } => scale,
                Fix::GotLow | Fix::DescriptorLoad => 3,
                Fix::DescriptorAdd => 0,
                // A vector register of 16 bytes has the size bits of a byte and one more bit.
                _ => (word >> 30) + if word & 0x0480_0000 == 0x0480_0000 { 4 } else { 0 },
            };
            let low = (value & 0xfff) as u32;
            if low.trailing_zeros() < scale {
                return None;
            }
            let held = if implicit { (word >> 10) & 0xfff } else { 0 };
            let number = (held + (low >> scale)) & (0xfff_u32 >> scale);
            Some(word & !(0xfff << 10) | number << 10)
        }
        Fix::SectionHigh => {
            let held = if implicit { (word >> 10) & 0xfff } else { 0 };
            let number = (held + ((value >> 12) & 0xfff) as u32) & 0xfff;
            Some(word & !(0xfff << 10) | number << 10)
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::super::elf::tests::{PROGBITS, RELA, STRTAB, SYMTAB, Section, file, rela, symbols};
    use super::*;

    fn load(file: &[u8]) -> Result<Image, LoadError> {
        super::load(file, BASE).map(|(image, _)| image)
    }

    fn names(image: &Image) -> Vec<(u64, &str)> {
        image.names.iter().map(|(&address, name)| (address, name.as_str())).collect()
    }

    fn starts(image: &Image) -> Vec<(u64, Option<&str>)> {
        image.functions.iter().map(|f| (f.address, f.name.as_deref())).collect()
    }

    pub(in super::super) fn elf_object() -> Vec<u8> {
        // call helper; call [rip+b@GOTPCREL]; ret
        let a = vec![0xe8, 0, 0, 0, 0, 0xff, 0x15, 0, 0, 0, 0, 0xc3];
        let (symtab, strtab) = symbols(&[("a", 0x12, 1, 0, 12), ("b", 0x12, 2, 0, 1), ("helper", 0x10, 0, 0, 0)]);
        // The third relocation reaches past the section and is left alone.
        let text = rela(&[(1, 4, 3, -4), (7, 9, 2, -4), (100, 2, 2, 0)]);
        let data = rela(&[(0, 1, 2, 0)]);
        let section = |name, kind, flags, data, link, info| Section { name, kind, flags, address: 0, data, link, info };
        file(
            1,
            62,
            0,
            &[
                section(".text.a", PROGBITS, 6, a, 0, 0),
                section(".text.b", PROGBITS, 6, vec![0xc3], 0, 0),
                section(".data", PROGBITS, 3, vec![0; 8], 0, 0),
                section(".rela.text.a", RELA, 0, text, 6, 1),
                section(".rela.data", RELA, 0, data, 6, 3),
                section(".symtab", SYMTAB, 0, symtab, 7, 1),
                section(".strtab", STRTAB, 0, strtab, 0, 0),
                section(".debug_info", PROGBITS, 0, vec![1; 4], 0, 0),
            ],
        )
    }

    #[test]
    fn an_elf_object_is_laid_out_and_relocated() {
        let image = load(&elf_object()).unwrap();
        let addresses: Vec<u64> = image.segments.iter().map(|s| s.address).collect();
        assert_eq!(addresses, [0x1_0000, 0x1_0020, 0x1_0040]);
        // To 0x1000_0000 from 0x10005, and to 0x10020 from 0x1000b.
        let code = [0xe8, 0xfb, 0xff, 0xfe, 0x0f, 0xff, 0x15, 0x15, 0, 0, 0, 0xc3];
        assert_eq!(image.read(0x1_0000, 12), Some(&code[..]));
        assert_eq!(image.read(0x1_0040, 8), Some(&0x1_0020u64.to_le_bytes()[..]));
        assert_eq!(names(&image), [(0x1_0000, "a"), (0x1_0020, "b"), (0x1000_0000, "helper")]);
        assert_eq!(image.pointers, [0x1_0040]);
        assert_eq!(starts(&image), [(0x1_0000, Some("a")), (0x1_0020, Some("b"))]);
    }

    fn coff_object(machine: u16) -> Vec<u8> {
        // call helper; mov dword [rip+counter], 1; ret
        let code = [0xe8, 0, 0, 0, 0, 0xc7, 0x05, 0, 0, 0, 0, 1, 0, 0, 0, 0xc3];
        coff(machine, &code, &[(1, 1, 4), (7, 2, 8)])
    }

    /// `kernel` with the code, and `helper` and `counter` from outside. Relocations are (offset, symbol, type).
    fn coff(machine: u16, code: &[u8], relocations: &[(u32, u32, u16)]) -> Vec<u8> {
        let debug = [1, 2, 3, 4];
        let code_at = 20 + 2 * 40;
        let relocations_at = code_at + code.len() as u32;
        let debug_at = relocations_at + relocations.len() as u32 * 10;
        let symbols_at = debug_at + debug.len() as u32;

        let mut out = Vec::new();
        out.extend(machine.to_le_bytes());
        out.extend(2u16.to_le_bytes());
        for word in [0, symbols_at, 3, 0] {
            out.extend(u32::to_le_bytes(word));
        }
        let mut header = |name: &[u8; 8], size: u32, at: u32, relocations: u32, count: u16, flags: u32| {
            out.extend(name);
            for word in [0, 0, size, at, relocations, 0] {
                out.extend(u32::to_le_bytes(word));
            }
            out.extend(count.to_le_bytes());
            out.extend(0u16.to_le_bytes());
            out.extend(flags.to_le_bytes());
        };
        let count = relocations.len() as u16;
        header(b".text$mn", code.len() as u32, code_at, relocations_at, count, 0x6050_0020);
        header(b".debug$S", debug.len() as u32, debug_at, 0, 0, 0x4210_0040);
        out.extend(code);
        for &(at, symbol, kind) in relocations {
            out.extend(at.to_le_bytes());
            out.extend(symbol.to_le_bytes());
            out.extend(kind.to_le_bytes());
        }
        out.extend(debug);
        for (name, section, kind) in [(b"kernel\0\0", 1u16, 0x20u16), (b"helper\0\0", 0, 0x20), (b"counter\0", 0, 0)] {
            out.extend(name);
            out.extend(0u32.to_le_bytes());
            out.extend(section.to_le_bytes());
            out.extend(kind.to_le_bytes());
            out.extend([2, 0]);
        }
        out.extend(4u32.to_le_bytes());
        out
    }

    #[test]
    fn a_coff_object_is_laid_out_and_relocated() {
        let image = load(&coff_object(0x8664)).unwrap();
        assert_eq!(image.segments.len(), 1);
        // The second field ends 4 bytes before its instruction does: REL32_4.
        let code = [0xe8, 0xfb, 0xff, 0xfe, 0x0f, 0xc7, 0x05, 0x01, 0x00, 0xff, 0x0f, 1, 0, 0, 0, 0xc3];
        assert_eq!(image.read(0x1_0000, 16), Some(&code[..]));
        assert_eq!(names(&image), [(0x1_0000, "kernel"), (0x1000_0000, "helper"), (0x1000_0010, "counter")]);
        assert_eq!(starts(&image), [(0x1_0000, Some("kernel"))]);
    }

    fn words(list: &[u32]) -> Vec<u8> {
        list.iter().flat_map(|word| word.to_le_bytes()).collect()
    }

    #[test]
    fn an_aarch64_elf_object_is_relocated() {
        // bl ext; adrp x8, d; add x8, x8, :lo12:d; ldr x0, [x8, :lo12:d]; adrp x9, :got:ext;
        // ldr x9, [x9, :got_lo12:ext]; tbz w0, #0, b; b.eq b; ret
        let a = words(&[
            0x9400_0000,
            0x9000_0008,
            0x9100_0108,
            0xf940_0100,
            0x9000_0009,
            0xf940_0129,
            0x3600_0000,
            0x5400_0000,
            0xd65f_03c0,
        ]);
        let (symtab, strtab) =
            symbols(&[("a", 0x12, 1, 0, 36), ("d", 0x11, 2, 8, 8), ("b", 0x12, 3, 0, 4), ("ext", 0x10, 0, 0, 0)]);
        let text = rela(&[
            (0, 283, 4, 0),
            (4, 275, 2, 0),
            (8, 277, 2, 0),
            (12, 286, 2, 0),
            (16, 311, 4, 0),
            (20, 312, 4, 0),
            (24, 279, 3, 0),
            (28, 280, 3, 0),
        ]);
        let data = rela(&[(0, 257, 3, 0)]);
        let section = |name, kind, flags, data, link, info| Section { name, kind, flags, address: 0, data, link, info };
        let bytes = file(
            1,
            183,
            0,
            &[
                section(".text.a", PROGBITS, 6, a, 0, 0),
                section(".data", PROGBITS, 3, vec![0; 16], 0, 0),
                section(".text.b", PROGBITS, 6, words(&[0xd65f_03c0]), 0, 0),
                section(".rela.text.a", RELA, 0, text, 6, 1),
                section(".rela.data", RELA, 0, data, 6, 2),
                section(".symtab", SYMTAB, 0, symtab, 7, 1),
                section(".strtab", STRTAB, 0, strtab, 0, 0),
            ],
        );
        let image = load(&bytes).unwrap();
        assert_eq!(image.arch, Arch::Aarch64);
        let code = words(&[
            0x9407_c000,
            0x9000_0008,
            0x9101_2108,
            0xf940_2500,
            0x9000_0f89,
            0xf940_0929,
            0x3600_0240,
            0x5400_0220,
            0xd65f_03c0,
        ]);
        assert_eq!(image.read(0x1_0000, 36), Some(&code[..]));
        assert_eq!(image.read(0x1_0040, 8), Some(&0x1_0060u64.to_le_bytes()[..]));
        assert_eq!(image.read(0x20_0010, 8), Some(&0x20_0000u64.to_le_bytes()[..]));
        assert_eq!(names(&image), [(0x1_0000, "a"), (0x1_0060, "b"), (0x20_0000, "ext"), (0x20_0010, "ext")]);
        assert_eq!(starts(&image), [(0x1_0000, Some("a")), (0x1_0060, Some("b"))]);
    }

    #[test]
    fn an_aarch64_coff_object_is_relocated() {
        // bl helper; adrp x8, counter; ldr w0, [x8, :lo12:counter+4]; add x9, x8, :lo12:counter; ret
        let code = words(&[0x9400_0000, 0x9000_0008, 0xb940_0500, 0x9100_0109, 0xd65f_03c0]);
        let image = load(&coff(0xaa64, &code, &[(0, 1, 3), (4, 2, 4), (8, 2, 7), (12, 2, 6)])).unwrap();
        assert_eq!(image.arch, Arch::Aarch64);
        let code = words(&[0x9407_c000, 0x9000_0f88, 0xb940_1500, 0x9100_4109, 0xd65f_03c0]);
        assert_eq!(image.read(0x1_0000, 20), Some(&code[..]));
        assert_eq!(names(&image), [(0x1_0000, "kernel"), (0x20_0000, "helper"), (0x20_0010, "counter")]);
    }

    #[test]
    fn thread_locals_of_an_aarch64_elf_object() {
        // TLSDESC of b: adrp x0; ldr x1, [x0]; add x0, x0, #0; blr x1. TLSIE of ext: adrp x8; ldr x8, [x8].
        // TLSLE of a: add x8, x9, #0, lsl #12; add x8, x8, #0. ret
        let code = words(&[
            0x9000_0000,
            0xf940_0001,
            0x9100_0000,
            0xd63f_0020,
            0x9000_0008,
            0xf940_0108,
            0x9140_0128,
            0x9100_0108,
            0xd65f_03c0,
        ]);
        // STT_TLS is 6. `a` is in .tdata, `b` in .tbss, `ext` is from outside.
        let (symtab, strtab) =
            symbols(&[("kernel", 0x12, 1, 0, 36), ("a", 0x16, 2, 0, 4), ("b", 0x16, 3, 4, 4), ("ext", 0x16, 0, 0, 0)]);
        let text = rela(&[
            (0, 562, 3, 0),
            (4, 563, 3, 0),
            (8, 564, 3, 0),
            (12, 569, 3, 0),
            (16, 541, 4, 0),
            (20, 542, 4, 0),
            (24, 549, 2, 0),
            (28, 551, 2, 0),
        ]);
        let section = |name, kind, flags, data, link, info| Section { name, kind, flags, address: 0, data, link, info };
        let bytes = file(
            1,
            183,
            0,
            &[
                section(".text", PROGBITS, 6, code, 0, 0),
                section(".tdata", PROGBITS, 0x403, vec![0; 4], 0, 0),
                // SHT_NOBITS
                section(".tbss", 8, 0x403, vec![0; 8], 0, 0),
                section(".rela.text", RELA, 0, text, 5, 1),
                section(".symtab", SYMTAB, 0, symtab, 6, 1),
                section(".strtab", STRTAB, 0, strtab, 0, 0),
            ],
        );
        let image = load(&bytes).unwrap();
        let code = words(&[
            0x9000_0f80,
            0xf940_0801,
            0x9100_6000,
            0xd63f_0020,
            0x9000_0f88,
            0xf940_1108,
            0x9140_0128,
            0x9100_0108,
            0xd65f_03c0,
        ]);
        assert_eq!(image.read(0x1_0000, 36), Some(&code[..]));
        // Nothing at .tdata and .tbss, and nothing where the resolver of `b` is loaded from, at 0x200010.
        let expected = [(0x1_0000, "kernel"), (0x20_0000, "ext"), (0x20_0018, "b"), (0x20_0020, "ext")];
        assert_eq!(names(&image), expected);
        let a = || ("a".to_owned(), 0);
        assert_eq!(image.thread_offsets, BTreeMap::from([(0x1_0018, a()), (0x1_001c, a())]));
    }

    #[test]
    fn thread_locals_in_loads_and_stores() {
        // ldr w10, [x9]; str x10, [x9]; ret
        let code = words(&[0xb940_012a, 0xf900_012a, 0xd65f_03c0]);
        let (symtab, strtab) = symbols(&[("kernel", 0x12, 1, 0, 12), ("a", 0x16, 2, 0, 16)]);
        // The third has no symbol and the fourth is in data: neither names anything.
        let text = rela(&[(0, 557, 2, 4), (4, 558, 2, 0), (8, 551, 0, 0)]);
        let data = rela(&[(0, 551, 2, 0)]);
        let section = |name, kind, flags, data, link, info| Section { name, kind, flags, address: 0, data, link, info };
        let bytes = file(
            1,
            183,
            0,
            &[
                section(".text", PROGBITS, 6, code.clone(), 0, 0),
                section(".tdata", PROGBITS, 0x403, vec![0; 16], 0, 0),
                section(".rela.text", RELA, 0, text, 5, 1),
                section(".rela.tdata", RELA, 0, data, 5, 2),
                section(".symtab", SYMTAB, 0, symtab, 6, 1),
                section(".strtab", STRTAB, 0, strtab, 0, 0),
            ],
        );
        let image = load(&bytes).unwrap();
        assert_eq!(image.read(0x1_0000, 12), Some(&code[..]));
        let expected = BTreeMap::from([(0x1_0000, ("a".to_owned(), 4)), (0x1_0004, ("a".to_owned(), 0))]);
        assert_eq!(image.thread_offsets, expected);
    }

    /// Makes `counter`, the last symbol of `coff`, a symbol at `offset` in the code section.
    fn define_counter(file: &mut [u8], offset: u32) {
        // Its record of 18 bytes and the length of the string table end the file.
        let record = file.len() - 4 - 18;
        file[record + 8..record + 12].copy_from_slice(&offset.to_le_bytes());
        file[record + 12..record + 14].copy_from_slice(&1u16.to_le_bytes());
    }

    #[test]
    fn a_section_offset_is_that_of_the_symbol() {
        // mov eax, [rax+counter@secrel+4]; ret
        let mut file = coff(0x8664, &[0x8b, 0x80, 4, 0, 0, 0, 0xc3], &[(2, 2, 0xb)]);
        define_counter(&mut file, 0x1234);
        let image = load(&file).unwrap();
        assert_eq!(image.read(0x1_0000, 7), Some(&[0x8b, 0x80, 0x38, 0x12, 0, 0, 0xc3][..]));

        // add x9, x8, :secrel_hi12:counter; add x9, x9, :secrel_lo12:counter; ldr w0, [x9, :secrel_lo12:counter];
        // .secrel32 counter+4
        let code = words(&[0x9140_0109, 0x9100_0129, 0xb940_0120, 4]);
        let mut file = coff(0xaa64, &code, &[(0, 2, 0xa), (4, 2, 9), (8, 2, 0xb), (12, 2, 8)]);
        define_counter(&mut file, 0x1234);
        let image = load(&file).unwrap();
        let code = words(&[0x9140_0509, 0x9108_d129, 0xb942_3520, 0x1238]);
        assert_eq!(image.read(0x1_0000, 16), Some(&code[..]));
    }

    #[test]
    fn many_headers_of_one_relocation_table_are_damage() {
        let (sections, relocations) = (20u32, 100u16);
        let table_at = 20 + sections * 40;
        let mut file = Vec::new();
        file.extend(0x8664u16.to_le_bytes());
        file.extend((sections as u16).to_le_bytes());
        for word in [0, table_at + u32::from(relocations) * 10, 0, 0] {
            file.extend(u32::to_le_bytes(word));
        }
        for _ in 0..sections {
            file.extend(b".text\0\0\0");
            for word in [0, 0, 4, 0, table_at, 0] {
                file.extend(u32::to_le_bytes(word));
            }
            file.extend(relocations.to_le_bytes());
            file.extend(0u16.to_le_bytes());
            // Code with no data in the file.
            file.extend(0x6000_0080u32.to_le_bytes());
        }
        file.resize(file.len() + usize::from(relocations) * 10, 0);
        file.extend(4u32.to_le_bytes());
        assert_eq!(load(&file), Err(LoadError::Damaged("relocations")));
    }

    #[test]
    fn many_symbols_with_one_long_name_are_damage() {
        let (symbols, length) = (1100u32, 1u32 << 16);
        let mut file = Vec::new();
        file.extend(0x8664u16.to_le_bytes());
        file.extend(0u16.to_le_bytes());
        for word in [0, 20, symbols, 0] {
            file.extend(u32::to_le_bytes(word));
        }
        for _ in 0..symbols {
            // The name at offset 4 of the string table; undefined and external.
            for word in [0, 4, 0, 0] {
                file.extend(u32::to_le_bytes(word));
            }
            file.extend([2, 0]);
        }
        file.extend((4 + length + 1).to_le_bytes());
        file.resize(file.len() + length as usize, b'a');
        file.push(0);
        assert_eq!(load(&file), Err(LoadError::Damaged("symbol names")));
    }

    #[test]
    fn a_value_out_of_reach_leaves_the_instruction() {
        let branch = Fix::Branch { bits: 14, at: 5 };
        assert_eq!(fixed(0x3600_0000, branch, 0x10_0000, 0, false), None);
        assert_eq!(fixed(0x3600_0000, branch, 6, 0, false), None);
        assert_eq!(fixed(0x9000_0000, Fix::Page, u64::MAX / 2, 0, false), None);
        assert_eq!(fixed(0xf940_0000, Fix::GotLow, 4, 0, false), None);
    }

    #[test]
    fn what_is_not_read() {
        assert_eq!(load(b""), Err(LoadError::Format));
        assert_eq!(load(b"not an object file"), Err(LoadError::Format));
        assert_eq!(load(&file(3, 62, 0, &[])), Err(LoadError::Format));
        // i386.
        assert_eq!(load(&coff_object(0x014c)), Err(LoadError::Machine));
        assert!(load(&coff_object(0x8664)[..50]).is_err());
    }
}
