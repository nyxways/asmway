//! ELF executables and shared libraries.

use std::collections::BTreeMap;
use std::ops::Range;

use object::{
    Architecture, Object, ObjectKind, ObjectSection, ObjectSymbol, ObjectSymbolTable, RelocationFlags,
    RelocationTarget, SectionFlags, SymbolKind, elf,
};

use super::{DebugId, Known, LoadError, MAX_NAMES, a64_stubs, eh_frame};
use crate::model::{Arch, Function, Image, Segment};

/// A section header can claim any size for memory that the file does not hold.
const ZERO_LIMIT: usize = 64 << 20;

pub(super) fn debug_id(file: &[u8]) -> Option<DebugId> {
    let object = object::File::parse(file).ok()?;
    let id = object.build_id().ok()??;
    let key = id.iter().map(|byte| format!("{byte:02x}")).collect();
    (!id.is_empty()).then(|| DebugId { name: "debuginfo".to_owned(), key, of_elf: true })
}

/// The functions that a debug file names, which the program was stripped of.
fn debug_functions(object: &object::File<'_>, debug: &[u8], budget: &mut usize) -> Result<Vec<Known>, LoadError> {
    let debug = object::File::parse(debug).map_err(|_| LoadError::Damaged("debug file"))?;
    let id = |object: &object::File<'_>| object.build_id().ok().flatten().map(<[u8]>::to_vec);
    if id(object).is_none() || id(object) != id(&debug) {
        return Err(LoadError::OtherBuild);
    }
    let mut symbols = known(debug.symbols(), SymbolKind::Text, budget)?;
    usual_names_first(&mut symbols);
    Ok(symbols)
}

pub(super) fn load(file: &[u8], debug: Option<&[u8]>) -> Result<Image, LoadError> {
    if !file.starts_with(b"\x7fELF") {
        return Err(LoadError::Format);
    }
    let object = object::File::parse(file).map_err(|_| LoadError::Damaged("ELF headers"))?;
    if !matches!(object.kind(), ObjectKind::Executable | ObjectKind::Dynamic) {
        return Err(LoadError::Format);
    }
    let arch = match object.architecture() {
        Architecture::X86_64 => Arch::X86_64,
        Architecture::Aarch64 => Arch::Aarch64,
        _ => return Err(LoadError::Machine),
    };

    // One limit for all, as many headers can name the same bytes of the file.
    let mut segments = segments(&object, file.len().saturating_add(ZERO_LIMIT))?;

    let mut budget = MAX_NAMES;
    let mut symbols = known(object.symbols(), SymbolKind::Text, &mut budget)?;
    let mut dynamic = known(object.dynamic_symbols(), SymbolKind::Text, &mut budget)?;
    usual_names_first(&mut symbols);
    usual_names_first(&mut dynamic);
    let data = [
        known(object.symbols(), SymbolKind::Data, &mut budget)?,
        known(object.dynamic_symbols(), SymbolKind::Data, &mut budget)?,
    ];
    let mut exported: Vec<u64> = dynamic.iter().chain(&data[1]).map(|known| known.address).collect();
    exported.sort_unstable();
    let hidden = debug.map(|debug| debug_functions(&object, debug, &mut budget)).transpose()?;
    // After the names that the program has, which are those that others call it by.
    let mut lists = vec![symbols, dynamic, hidden.unwrap_or_default()];
    let mut names = BTreeMap::new();
    for known in lists.iter().flatten() {
        if let Some(name) = &known.name {
            names.entry(known.address).or_insert_with(|| name.clone());
        }
    }
    // Any number of headers can name the same bytes of the file, as relocations and as stubs.
    let slots = import_slots(&object, arch, file.len(), &mut budget)?;
    let mut room = file.len();
    for section in object.sections() {
        if matches!(section.name_bytes(), Ok(b".plt" | b".plt.sec" | b".plt.got")) {
            let code = section.data().map_err(|_| LoadError::Damaged("ELF section"))?;
            room = room.checked_sub(code.len()).ok_or(LoadError::Damaged("ELF section"))?;
            if arch == Arch::Aarch64 {
                for (address, name) in a64_stubs(section.address(), code, &slots) {
                    names.entry(address).or_insert(name);
                }
            } else {
                name_stubs(section.address(), code, &slots, &mut names);
            }
        }
    }
    for (slot, name) in slots {
        names.entry(slot).or_insert(name);
    }

    let entry = Some(object.entry()).filter(|&address| address != 0);
    let entry: Vec<Known> = entry.map(|address| Known { address, size: None, name: None }).into_iter().collect();
    // The frame entries come after the symbols: they only add the functions that no symbol names.
    let named = super::functions(&segments, &lists);
    lists.extend([frame_functions(&object, &named), entry]);
    let functions = super::functions(&segments, &lists);
    let variables = super::variables(&segments, &data);
    let mut pointers = relocate(&object, arch, &mut segments, file.len())?;
    if object.kind() == ObjectKind::Executable {
        pointers.extend(super::fixed_pointers(&segments, &functions, &variables));
    }
    pointers.sort_unstable();
    pointers.dedup();
    let base = object.relative_address_base();
    let mut image = Image { arch, base, segments, functions, names, variables, pointers, exported, ..Image::default() };
    super::hidden::add(&mut image, &[], false);
    Ok(image)
}

/// Writes the addresses inside the file that the dynamic linker would, and gives their places.
fn relocate(
    object: &object::File<'_>,
    arch: Arch,
    segments: &mut [Segment],
    limit: usize,
) -> Result<Vec<u64>, LoadError> {
    const DAMAGED: LoadError = LoadError::Damaged("relocations");
    let (relative, absolute) = match arch {
        Arch::Aarch64 => (elf::R_AARCH64_RELATIVE, elf::R_AARCH64_ABS64),
        _ => (elf::R_X86_64_RELATIVE, elf::R_X86_64_64),
    };
    let mut places = Vec::new();
    let table = object.dynamic_symbol_table();
    for (count, (place, relocation)) in object.dynamic_relocations().into_iter().flatten().enumerate() {
        if count >= limit {
            return Err(DAMAGED);
        }
        let RelocationFlags::Elf { r_type } = relocation.flags() else { continue };
        let value = if r_type == relative {
            Some(relocation.addend().cast_unsigned())
        } else if r_type == absolute
            && let RelocationTarget::Symbol(index) = relocation.target()
        {
            let symbol = table.as_ref().and_then(|table| table.symbol_by_index(index).ok());
            let defined = symbol.filter(|symbol| symbol.is_definition() && symbol.address() != 0);
            defined.map(|symbol| symbol.address().wrapping_add_signed(relocation.addend()))
        } else {
            None
        };
        if value.is_some_and(|value| super::put(segments, place, value)) {
            places.push(place);
        }
    }
    // The packed form: a place, or a bit for each of the 63 words after the last one. The addresses are there already.
    let packed = object.sections().find(|section| section.name_bytes() == Ok(b".relr.dyn"));
    let packed = packed.map(|section| section.data()).transpose().map_err(|_| DAMAGED)?.unwrap_or_default();
    let mut next = 0_u64;
    for word in packed.as_chunks::<8>().0 {
        let word = u64::from_le_bytes(*word);
        if word & 1 == 0 {
            places.push(word);
            next = word.wrapping_add(8);
        } else {
            places.extend((0..63).filter(|bit| word >> (bit + 1) & 1 != 0).map(|bit| next.wrapping_add(bit * 8)));
            next = next.wrapping_add(63 * 8);
        }
    }
    Ok(places)
}

/// The allocated sections, not the program headers: those do not tell code from read-only data next to it.
fn segments(object: &object::File<'_>, mut budget: usize) -> Result<Vec<Segment>, LoadError> {
    let mut allocated = Vec::new();
    for section in object.sections() {
        let SectionFlags::Elf { sh_type, sh_flags } = section.flags() else {
            continue;
        };
        // .tbss takes no room in memory: its addresses belong to what follows it.
        let tbss = sh_type == elf::SHT_NOBITS && sh_flags.contains(elf::SHF_TLS);
        if sh_flags.contains(elf::SHF_ALLOC) && !tbss {
            allocated.push((section.address(), section, sh_flags));
        }
    }
    allocated.sort_by_key(|&(address, ..)| address);

    let mut segments = Vec::new();
    let mut end = 0;
    for (address, section, flags) in allocated {
        let size = usize::try_from(section.size()).unwrap_or(usize::MAX).min(budget);
        if size == 0 || address < end {
            continue;
        }
        end = address.checked_add(size as u64).ok_or(LoadError::Damaged("ELF section address"))?;
        budget -= size;
        let data = section.data().map_err(|_| LoadError::Damaged("ELF section"))?;
        let mut bytes = data.get(..size.min(data.len())).unwrap_or_default().to_vec();
        bytes.resize(size, 0);
        segments.push(Segment {
            address,
            bytes,
            executable: flags.contains(elf::SHF_EXECINSTR),
            writable: flags.contains(elf::SHF_WRITE),
        });
    }
    Ok(segments)
}

/// The functions that `.eh_frame` starts, with the size of each entry. An entry that starts inside a function
/// of `named` is a part of it, and `.plt` has one entry for its whole section, which holds stubs.
fn frame_functions(object: &object::File<'_>, named: &[Function]) -> Vec<Known> {
    let Some((bytes, bases)) = eh_frame::section(object) else { return Vec::new() };
    let plt: Vec<Range<u64>> = object
        .sections()
        .filter(|section| matches!(section.name_bytes(), Ok(b".plt" | b".plt.sec" | b".plt.got")))
        .map(|section| section.address()..section.address().saturating_add(section.size()))
        .collect();
    eh_frame::entries(bytes, &bases)
        .into_iter()
        .filter(|fde| fde.end > fde.start && !plt.iter().any(|range| range.contains(&fde.start)))
        .filter(|fde| !inside(named, fde.start))
        .map(|fde| Known { address: fde.start, size: Some(fde.end - fde.start), name: None })
        .collect()
}

/// Whether a function of `named` starts before `address` and goes past it.
fn inside(named: &[Function], address: u64) -> bool {
    let before = named.partition_point(|function| function.address < address).checked_sub(1);
    let Some(function) = before.and_then(|at| named.get(at)) else { return false };
    address < function.address.saturating_add(function.size)
}

fn name_of<'data>(symbol: &impl ObjectSymbol<'data>, budget: &mut usize) -> Result<Option<String>, LoadError> {
    let name = symbol.name_bytes().ok().filter(|name| !name.is_empty());
    name.map(|name| super::name(name, budget)).transpose()
}

fn known<'data, S: ObjectSymbol<'data>>(
    symbols: impl Iterator<Item = S>,
    kind: SymbolKind,
    budget: &mut usize,
) -> Result<Vec<Known>, LoadError> {
    symbols
        .filter(|symbol| symbol.kind() == kind && symbol.is_definition() && symbol.address() != 0)
        .map(|symbol| {
            Ok(Known {
                address: symbol.address(),
                size: Some(symbol.size()).filter(|&size| size != 0),
                name: name_of(&symbol, budget)?,
            })
        })
        .collect()
}

/// A C library exports a function under several names, such as `free`, `cfree` and `__libc_free`, in the order of a hash
/// table. The first one in the list is shown.
fn usual_names_first(known: &mut [Known]) {
    known.sort_by_cached_key(|known| {
        let name = known.name.clone().unwrap_or_default();
        (name.starts_with('_'), name.len(), name)
    });
}

/// The GOT slots that the dynamic linker fills, each with the name of what it puts there.
fn import_slots(
    object: &object::File<'_>,
    arch: Arch,
    limit: usize,
    budget: &mut usize,
) -> Result<BTreeMap<u64, String>, LoadError> {
    let filled = if arch == Arch::Aarch64 {
        [elf::R_AARCH64_GLOB_DAT, elf::R_AARCH64_JUMP_SLOT]
    } else {
        [elf::R_X86_64_GLOB_DAT, elf::R_X86_64_JUMP_SLOT]
    };
    let mut slots = BTreeMap::new();
    let (Some(table), Some(relocations)) = (object.dynamic_symbol_table(), object.dynamic_relocations()) else {
        return Ok(slots);
    };
    for (count, (slot, relocation)) in relocations.enumerate() {
        if count >= limit {
            return Err(LoadError::Damaged("relocations"));
        }
        let RelocationFlags::Elf { r_type } = relocation.flags() else {
            continue;
        };
        if !filled.contains(&r_type) {
            continue;
        }
        let RelocationTarget::Symbol(index) = relocation.target() else {
            continue;
        };
        let Ok(symbol) = table.symbol_by_index(index) else {
            continue;
        };
        if let Some(name) = name_of(&symbol, budget)? {
            slots.insert(slot, name);
        }
    }
    Ok(slots)
}

/// A stub is `jmp [rip+slot]` (FF 25), perhaps with a bnd prefix, perhaps after `endbr64`.
fn name_stubs(address: u64, code: &[u8], slots: &BTreeMap<u64, String>, names: &mut BTreeMap<u64, String>) {
    for (at, window) in code.windows(6).enumerate() {
        let &[0xff, 0x25, a, b, c, d] = window else {
            continue;
        };
        let next = address.wrapping_add(at as u64).wrapping_add(6);
        let slot = next.wrapping_add_signed(i64::from(i32::from_le_bytes([a, b, c, d])));
        let Some(name) = slots.get(&slot) else {
            continue;
        };
        let mut before = code.get(..at).unwrap_or_default();
        before = before.strip_suffix(&[0xf2][..]).unwrap_or(before);
        before = before.strip_suffix(&[0xf3, 0x0f, 0x1e, 0xfa][..]).unwrap_or(before);
        names.entry(address.wrapping_add(before.len() as u64)).or_insert_with(|| name.clone());
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::model::Variable;

    pub(crate) const PROGBITS: u32 = 1;
    pub(crate) const SYMTAB: u32 = 2;
    pub(crate) const STRTAB: u32 = 3;
    pub(crate) const RELA: u32 = 4;
    const NOBITS: u32 = 8;
    const DYNSYM: u32 = 11;

    /// Section `i` of the list is section `i + 1` of the file.
    pub(crate) struct Section {
        pub(crate) name: &'static str,
        pub(crate) kind: u32,
        pub(crate) flags: u64,
        pub(crate) address: u64,
        pub(crate) data: Vec<u8>,
        pub(crate) link: u32,
        pub(crate) info: u32,
    }

    pub(crate) fn file(kind: u16, machine: u16, entry: u64, sections: &[Section]) -> Vec<u8> {
        let mut names = vec![0];
        let mut body: Vec<u8> = Vec::new();
        let mut headers = vec![0u8; 64];
        let mut header =
            |name: u32, kind: u32, flags: u64, address: u64, offset: u64, size: u64, link: u32, info: u32| {
                headers.extend(name.to_le_bytes());
                headers.extend(kind.to_le_bytes());
                headers.extend(flags.to_le_bytes());
                headers.extend(address.to_le_bytes());
                headers.extend(offset.to_le_bytes());
                headers.extend(size.to_le_bytes());
                headers.extend(link.to_le_bytes());
                headers.extend(info.to_le_bytes());
                headers.extend(1u64.to_le_bytes());
                let entry_size: u64 = if matches!(kind, SYMTAB | DYNSYM | RELA) { 24 } else { 0 };
                headers.extend(entry_size.to_le_bytes());
            };
        for s in sections {
            let name = names.len() as u32;
            names.extend(s.name.bytes());
            names.push(0);
            let offset = 64 + body.len() as u64;
            if s.kind != NOBITS {
                body.extend(&s.data);
            }
            header(name, s.kind, s.flags, s.address, offset, s.data.len() as u64, s.link, s.info);
        }
        header(0, STRTAB, 0, 0, 64 + body.len() as u64, names.len() as u64, 0, 0);
        body.extend(&names);

        let count = sections.len() as u16 + 2;
        let mut out = b"\x7fELF\x02\x01\x01".to_vec();
        out.resize(16, 0);
        out.extend(kind.to_le_bytes());
        out.extend(machine.to_le_bytes());
        out.extend(1u32.to_le_bytes());
        out.extend(entry.to_le_bytes());
        out.extend(0u64.to_le_bytes());
        out.extend((64 + body.len() as u64).to_le_bytes());
        out.extend(0u32.to_le_bytes());
        for half in [64, 56, 0, 64, count, count - 1] {
            out.extend(u16::to_le_bytes(half));
        }
        out.extend(body);
        out.extend(headers);
        out
    }

    /// The symbol table and its strings, from (name, info, section, value, size). Symbol 0 is added.
    pub(crate) fn symbols(list: &[(&str, u8, u16, u64, u64)]) -> (Vec<u8>, Vec<u8>) {
        let mut table = vec![0; 24];
        let mut strings = vec![0];
        for &(name, info, section, value, size) in list {
            table.extend((strings.len() as u32).to_le_bytes());
            table.extend([info, 0]);
            table.extend(section.to_le_bytes());
            table.extend(value.to_le_bytes());
            table.extend(size.to_le_bytes());
            strings.extend(name.bytes());
            strings.push(0);
        }
        (table, strings)
    }

    /// From (offset, type, symbol, addend).
    pub(crate) fn rela(list: &[(u64, u32, u64, i64)]) -> Vec<u8> {
        let mut out = Vec::new();
        for &(offset, kind, symbol, addend) in list {
            out.extend(offset.to_le_bytes());
            out.extend((symbol << 32 | u64::from(kind)).to_le_bytes());
            out.extend(addend.to_le_bytes());
        }
        out
    }

    fn section(name: &'static str, kind: u32, flags: u64, address: u64, data: Vec<u8>, link: u32) -> Section {
        Section { name, kind, flags, address, data, link, info: 0 }
    }

    fn library(machine: u16) -> Vec<u8> {
        let mut plt = vec![0xf3, 0x0f, 0x1e, 0xfa, 0xf2, 0xff, 0x25];
        plt.extend((0x3000i32 - 0x200b).to_le_bytes());
        plt.resize(16, 0xcc);
        plt.extend([0xff, 0x25]);
        plt.extend((0x3008i32 - 0x2016).to_le_bytes());
        // A jump through a slot that nothing fills.
        plt.extend([0xff, 0x25, 0, 0, 0, 0]);
        let (dynsym, dynstr) = symbols(&[("puts", 0x12, 0, 0, 0), ("free", 0x12, 0, 0, 0)]);
        let (symtab, strtab) = symbols(&[("main", 0x12, 1, 0x1000, 3)]);
        file(
            3,
            machine,
            0x1000,
            &[
                section(".text", PROGBITS, 6, 0x1000, vec![0x31, 0xc0, 0xc3], 0),
                section(".plt", PROGBITS, 6, 0x2000, plt, 0),
                section(".got", PROGBITS, 3, 0x3000, vec![0; 16], 0),
                section(".bss", NOBITS, 3, 0x4000, vec![0; 32], 0),
                section(".dynsym", DYNSYM, 2, 0x5000, dynsym, 6),
                section(".dynstr", STRTAB, 2, 0x6000, dynstr, 0),
                section(".rela.plt", RELA, 2, 0x7000, rela(&[(0x3000, 7, 1, 0), (0x3008, 6, 2, 0)]), 5),
                section(".symtab", SYMTAB, 0, 0, symtab, 9),
                section(".strtab", STRTAB, 0, 0, strtab, 0),
            ],
        )
    }

    #[test]
    fn a_function_has_the_name_that_programs_call() {
        let named = |name: &str| Known { address: 1, size: None, name: Some(name.to_owned()) };
        let mut list = ["__libc_free", "cfree", "free", "_ZN1aC2Ev", "_ZN1aC1Ev"].map(named);
        usual_names_first(&mut list);
        assert_eq!(list, ["free", "cfree", "_ZN1aC1Ev", "_ZN1aC2Ev", "__libc_free"].map(named));
    }

    #[test]
    fn sections_symbols_and_plt_stubs() {
        let image = load(&library(62), None).unwrap();
        let addresses: Vec<u64> = image.segments.iter().map(|s| s.address).collect();
        assert_eq!(addresses, [0x1000, 0x2000, 0x3000, 0x4000, 0x5000, 0x6000, 0x7000]);
        assert_eq!(image.read(0x4000, 32), Some(&[0; 32][..]));
        assert!(image.segments[0].executable && !image.segments[0].writable);
        assert!(!image.segments[3].executable && image.segments[3].writable);
        assert_eq!(image.functions, [Function { address: 0x1000, size: 3, name: Some("main".into()) }]);
        let names: Vec<(u64, &str)> = image.names.iter().map(|(&a, n)| (a, n.as_str())).collect();
        assert_eq!(names, [(0x1000, "main"), (0x2000, "puts"), (0x2010, "free"), (0x3000, "puts"), (0x3008, "free")]);
    }

    #[test]
    fn a_debug_file_names_what_was_stripped() {
        const NOTE: u32 = 7;
        let note = |id: u8| {
            let mut note: Vec<u8> = [4_u32, 4, 3].iter().flat_map(|word| word.to_le_bytes()).collect();
            note.extend(*b"GNU\0");
            note.extend([id; 4]);
            section(".note.gnu.build-id", NOTE, 2, 0x100, note, 0)
        };
        let code = || section(".text", PROGBITS, 6, 0x1000, vec![0xc3; 8], 0);
        let stripped = file(3, 62, 0, &[code(), note(1)]);
        let debug = |id| {
            let (symtab, strtab) = symbols(&[("inner", 0x02, 1, 0x1000, 8)]);
            let tables = [section(".symtab", SYMTAB, 0, 0, symtab, 4), section(".strtab", STRTAB, 0, 0, strtab, 0)];
            let [symtab, strtab] = tables;
            file(3, 62, 0, &[code(), note(id), symtab, strtab])
        };
        let id = debug_id(&stripped).unwrap();
        assert_eq!((id.name.as_str(), id.key.as_str()), ("debuginfo", "01010101"));
        let image = load(&stripped, Some(&debug(1))).unwrap();
        assert_eq!(image.functions, [Function { address: 0x1000, size: 8, name: Some("inner".into()) }]);
        assert_eq!(load(&stripped, Some(&debug(2))), Err(LoadError::OtherBuild));
    }

    #[test]
    fn variables_and_the_addresses_in_data() {
        let (dynsym, dynstr) = symbols(&[("shared", 0x11, 2, 0x3010, 8)]);
        let (symtab, strtab) = symbols(&[("main", 0x12, 1, 0x1000, 3), ("table", 0x01, 2, 0x3000, 16)]);
        // To main, to 4 bytes into `shared`, and one that lies in no section.
        let relocations = rela(&[(0x3000, 8, 0, 0x1000), (0x3008, 1, 1, 4), (0x9000, 8, 0, 0x1000)]);
        // The words at 0x3018, and with bits at 0x3020 and 0x3030.
        let packed = [0x3018_u64, 0b1011].iter().flat_map(|word| word.to_le_bytes()).collect();
        let image = load(
            &file(
                3,
                62,
                0,
                &[
                    section(".text", PROGBITS, 6, 0x1000, vec![0x31, 0xc0, 0xc3], 0),
                    section(".data", PROGBITS, 3, 0x3000, vec![0; 64], 0),
                    section(".dynsym", DYNSYM, 2, 0x5000, dynsym, 4),
                    section(".dynstr", STRTAB, 2, 0x6000, dynstr, 0),
                    section(".rela.dyn", RELA, 2, 0x7000, relocations, 3),
                    section(".symtab", SYMTAB, 0, 0, symtab, 7),
                    section(".strtab", STRTAB, 0, 0, strtab, 0),
                    section(".relr.dyn", PROGBITS, 2, 0x8000, packed, 0),
                ],
            ),
            None,
        )
        .unwrap();
        let variable = |address, size, name: &str| Variable { address, size: Some(size), name: name.to_owned() };
        assert_eq!(image.variables, [variable(0x3000, 16, "table"), variable(0x3010, 8, "shared")]);
        assert_eq!(image.pointers, [0x3000, 0x3008, 0x3018, 0x3020, 0x3030]);
        assert_eq!(image.read(0x3000, 8), Some(&0x1000_u64.to_le_bytes()[..]));
        assert_eq!(image.read(0x3008, 8), Some(&0x3014_u64.to_le_bytes()[..]));
    }

    #[test]
    fn what_is_not_read() {
        assert_eq!(load(b"MZ", None), Err(LoadError::Format));
        assert!(matches!(load(b"\x7fELF\x02\x01\x01", None), Err(LoadError::Damaged(_))));
        // RISC-V.
        assert_eq!(load(&library(243), None), Err(LoadError::Machine));
        assert_eq!(load(&file(1, 62, 0, &[]), None), Err(LoadError::Format));
    }

    #[test]
    fn aarch64_plt_stubs() {
        // bti c; adrp x16; ldr x17, [x16]; add x16, x16, #0; br x17, then the slot 8 further without bti and add.
        let plt = [
            0xd503_245f_u32,
            0xb000_0010,
            0xf940_0211,
            0x9100_0210,
            0xd61f_0220,
            0xb000_0010,
            0xf940_0611,
            0xd61f_0220,
        ];
        let plt = plt.iter().flat_map(|word| word.to_le_bytes()).collect();
        let (dynsym, dynstr) = symbols(&[("puts", 0x12, 0, 0, 0), ("free", 0x12, 0, 0, 0)]);
        let bytes = file(
            3,
            183,
            0,
            &[
                section(".plt", PROGBITS, 6, 0x2000, plt, 0),
                section(".got", PROGBITS, 3, 0x3000, vec![0; 16], 0),
                section(".dynsym", DYNSYM, 2, 0x5000, dynsym, 4),
                section(".dynstr", STRTAB, 2, 0x6000, dynstr, 0),
                section(".rela.plt", RELA, 2, 0x7000, rela(&[(0x3000, 1026, 1, 0), (0x3008, 1025, 2, 0)]), 3),
            ],
        );
        let image = load(&bytes, None).unwrap();
        assert_eq!(image.arch, Arch::Aarch64);
        let names: Vec<(u64, &str)> = image.names.iter().map(|(&a, n)| (a, n.as_str())).collect();
        assert_eq!(names, [(0x2000, "puts"), (0x2014, "free"), (0x3000, "puts"), (0x3008, "free")]);
    }

    #[test]
    fn many_symbols_with_one_long_name_are_damage() {
        let (mut symtab, _) = symbols(&[]);
        for _ in 0..1100 {
            // st_name 1, a global function at the start of section 1.
            symtab.extend(1u32.to_le_bytes());
            symtab.extend([0x12, 0]);
            symtab.extend(1u16.to_le_bytes());
            symtab.extend(0x1000u64.to_le_bytes());
            symtab.extend(1u64.to_le_bytes());
        }
        let mut strtab = vec![b'a'; 1 << 16];
        strtab[0] = 0;
        strtab.push(0);
        let bytes = file(
            3,
            62,
            0,
            &[
                section(".text", PROGBITS, 6, 0x1000, vec![0xc3], 0),
                section(".symtab", SYMTAB, 0, 0, symtab, 3),
                section(".strtab", STRTAB, 0, 0, strtab, 0),
            ],
        );
        assert_eq!(load(&bytes, None), Err(LoadError::Damaged("symbol names")));
    }

    #[test]
    fn a_huge_bss_is_cut() {
        let mut bytes = file(2, 62, 0, &[section(".bss", NOBITS, 3, 0x1000, Vec::new(), 0)]);
        let length = bytes.len();
        // sh_size of the first real header; three headers end the file.
        let at = length - 2 * 64 + 32;
        bytes[at..at + 8].copy_from_slice(&u64::MAX.to_le_bytes());
        let image = load(&bytes, None).unwrap();
        assert_eq!(image.segments[0].bytes.len(), length + ZERO_LIMIT);
    }

    /// A `.eh_frame` with one CIE without augmentation, and for each (start, length) an entry with absolute addresses.
    fn frame_entries(list: &[(u64, u64)]) -> Vec<u8> {
        let cie: [u8; 14] = [0, 0, 0, 0, 1, 0, 1, 0x78, 16, 0x0c, 7, 8, 0x90, 1];
        let mut bytes = (cie.len() as u32).to_le_bytes().to_vec();
        bytes.extend(cie);
        for &(start, length) in list {
            // The CIE pointer counts back from its own place to the CIE, at 0.
            let pointer = bytes.len() as u32 + 4;
            bytes.extend(20u32.to_le_bytes());
            bytes.extend(pointer.to_le_bytes());
            bytes.extend(start.to_le_bytes());
            bytes.extend(length.to_le_bytes());
        }
        bytes
    }

    #[test]
    fn a_stripped_file_has_the_functions_of_its_frames() {
        // Two functions with entries, and between them a leaf without one, which only the call at 0x1000 reaches.
        let mut text = vec![0xcc; 0x30];
        text[..6].copy_from_slice(&[0xe8, 0x1b, 0, 0, 0, 0xc3]);
        text[0x10..0x13].copy_from_slice(&[0x31, 0xc0, 0xc3]);
        text[0x20..0x23].copy_from_slice(&[0x89, 0xc8, 0xc3]);
        let bytes = file(
            3,
            62,
            0x1000,
            &[
                section(".text", PROGBITS, 6, 0x1000, text, 0),
                section(".eh_frame", PROGBITS, 2, 0x2000, frame_entries(&[(0x1000, 0x10), (0x1010, 0x10)]), 0),
            ],
        );
        let image = load(&bytes, None).unwrap();
        assert_eq!(
            image.functions,
            [
                Function { address: 0x1000, size: 0x10, name: None },
                Function { address: 0x1010, size: 0x10, name: None },
                Function { address: 0x1020, size: 3, name: None },
            ]
        );
    }

    #[test]
    fn an_entry_inside_a_named_function_is_a_part_of_it() {
        let (symtab, strtab) = symbols(&[("big", 0x12, 1, 0x1000, 0x30)]);
        let bytes = file(
            3,
            62,
            0,
            &[
                section(".text", PROGBITS, 6, 0x1000, vec![0xcc; 0x40], 0),
                section(".eh_frame", PROGBITS, 2, 0x2000, frame_entries(&[(0x1010, 0x10), (0x1030, 0x10)]), 0),
                section(".symtab", SYMTAB, 0, 0, symtab, 4),
                section(".strtab", STRTAB, 0, 0, strtab, 0),
            ],
        );
        let image = load(&bytes, None).unwrap();
        assert_eq!(
            image.functions,
            [
                Function { address: 0x1000, size: 0x30, name: Some("big".into()) },
                Function { address: 0x1030, size: 0x10, name: None },
            ]
        );
    }

    #[test]
    fn the_entry_of_plt_covers_stubs_and_is_no_function() {
        let bytes = file(
            3,
            62,
            0,
            &[
                section(".text", PROGBITS, 6, 0x1000, vec![0xc3], 0),
                section(".plt", PROGBITS, 6, 0x2000, vec![0xcc; 0x20], 0),
                section(".eh_frame", PROGBITS, 2, 0x3000, frame_entries(&[(0x1000, 1), (0x2000, 0x20)]), 0),
            ],
        );
        let image = load(&bytes, None).unwrap();
        assert_eq!(image.functions, [Function { address: 0x1000, size: 1, name: None }]);
    }

    #[test]
    fn damaged_frames_give_fewer_functions() {
        let whole = frame_entries(&[(0x1000, 8), (0x1008, 8)]);
        let mut damaged = Vec::new();
        for cut in 0..whole.len() {
            damaged.push(whole[..cut].to_vec());
        }
        for at in 0..whole.len() {
            for bit in 0..8 {
                let mut bytes = whole.clone();
                bytes[at] ^= 1 << bit;
                damaged.push(bytes);
            }
        }
        for frames in damaged {
            let bytes = file(
                3,
                62,
                0,
                &[
                    section(".text", PROGBITS, 6, 0x1000, vec![0xc3; 16], 0),
                    section(".eh_frame", PROGBITS, 2, 0x2000, frames, 0),
                ],
            );
            let image = load(&bytes, None).unwrap();
            assert!(image.functions.iter().all(|function| (0x1000..0x1010).contains(&function.address)));
        }
    }

    #[test]
    fn aarch64_frames_give_the_functions() {
        let words = [0xd65f_03c0_u32; 3];
        let text: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
        let bytes = file(
            3,
            183,
            0,
            &[
                section(".text", PROGBITS, 6, 0x1000, text, 0),
                section(".eh_frame", PROGBITS, 2, 0x2000, frame_entries(&[(0x1000, 8), (0x1008, 4)]), 0),
            ],
        );
        let image = load(&bytes, None).unwrap();
        assert_eq!(image.arch, Arch::Aarch64);
        assert_eq!(
            image.functions,
            [Function { address: 0x1000, size: 8, name: None }, Function { address: 0x1008, size: 4, name: None }]
        );
    }
}
