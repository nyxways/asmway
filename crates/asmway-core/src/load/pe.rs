//! PE images: `.exe` and `.dll`.

use std::collections::BTreeMap;
use std::ops::Range;

use object::read::pe::{ImageNtHeaders, ImageOptionalHeader, Import, PeFile64};
use object::{Architecture, LittleEndian as LE, Object, pe};

use super::{
    DebugId, Known, LoadError, MAX_NAMES, a64_stubs, fixed_pointers, functions, hidden, name, pdb, pdb_types, u32_at,
    variables,
};
use crate::model::{Arch, Image, Segment};
use crate::parallel::both;

/// The most memory that the sections of one image may ask for.
const MAX_IMAGE: u64 = 1 << 29;
/// In the flags of `UNWIND_INFO`, which are above the 3 bits of its version.
const UNW_FLAG_CHAININFO: u8 = 4;

/// What the debug information counts from, and the instruction set.
pub(super) fn head(file: &[u8]) -> Result<(u64, Arch), LoadError> {
    let parsed = PeFile64::parse(file).map_err(|_| LoadError::Damaged("PE headers"))?;
    Ok((parsed.nt_headers().optional_header().image_base(), arch(&parsed)))
}

/// `None`: the file names no PDB, or not by a name that can be one of a file.
pub(super) fn debug_id(file: &[u8]) -> Option<DebugId> {
    let parsed = PeFile64::parse(file).ok()?;
    let record = parsed.pdb_info().ok()??;
    // Often with the folder of the machine that linked it.
    let path = std::str::from_utf8(record.path()).ok()?;
    let name = path.rsplit(['/', '\\']).next()?;
    let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '+');
    let is_name = name.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_') && name.chars().all(plain);
    is_name.then(|| DebugId { name: name.to_owned(), key: server_key(&record.guid(), record.age()), of_elf: false })
}

/// As symbol servers name the folder of one build: the GUID as people write it without its dashes, then the age.
fn server_key(guid: &[u8; 16], age: u32) -> String {
    let [a, b, c, d, e, f, g, h, rest @ ..] = *guid;
    let start = [d, c, b, a, f, e, h, g];
    let mut key: String = start.iter().chain(&rest).map(|byte| format!("{byte:02X}")).collect();
    key.push_str(&format!("{age:X}"));
    key
}

fn arch(parsed: &PeFile64) -> Arch {
    if parsed.architecture() == Architecture::Aarch64 { Arch::Aarch64 } else { Arch::X86_64 }
}

pub(super) fn load(file: &[u8], debug: Option<&[u8]>) -> Result<Image, LoadError> {
    let parsed = PeFile64::parse(file).map_err(|_| LoadError::Damaged("PE headers"))?;
    let header = parsed.nt_headers().optional_header();
    let base = header.image_base();
    let arch = arch(&parsed);
    let mut image = Image { arch, base, segments: segments(&parsed, file, base)?, windows: true, ..Image::default() };

    let mut budget = MAX_NAMES;
    let exports = exports(&parsed, base, &mut budget)?;
    let (symbols, named_data) = match debug {
        Some(debug) => {
            let record = parsed.pdb_info().map_err(|_| LoadError::Damaged("debug directory"))?;
            let identity = record.map(|r| pdb::Identity { guid: r.guid(), age: r.age() });
            both(|| pdb::functions(debug, base, identity), || pdb_types::variables(debug, base))
        }
        None => (Ok(Vec::new()), Vec::new()),
    };
    let symbols = symbols?;
    let (unwound, parts) = exception_entries(&parsed, &image, base)?;
    let entry = match header.address_of_entry_point() {
        0 => Vec::new(),
        rva => vec![Known { address: base.wrapping_add(rva.into()), size: None, name: None }],
    };
    let lists = [exports, symbols, unwound, entry];
    image.functions = functions(&image.segments, &lists);

    let [exports, ..] = lists;
    image.exported = exports.iter().map(|known| known.address).collect();
    image.exported.sort_unstable();
    let data = [exports.clone(), named_data];
    image.variables = variables(&image.segments, &data);
    image.pointers = match pointers(&parsed, file, base)? {
        Some(places) => places,
        None => fixed_pointers(&image.segments, &image.functions, &image.variables),
    };
    let slots = imports(&parsed, base, &mut budget)?;
    let thunks = thunks(arch, &image.segments, &slots);
    let exported = exports.into_iter().filter_map(|k| Some((k.address, k.name?)));
    let defined = image.functions.iter().filter_map(|f| Some((f.address, f.name.clone()?)));
    for (address, name) in exported.chain(defined).chain(slots).chain(thunks) {
        image.names.entry(address).or_insert(name);
    }
    // Windows wants unwind data for every other part of a function.
    hidden::add(&mut image, &parts, arch == Arch::X86_64);
    Ok(image)
}

/// The places that hold an address. `None`: the file does not list them.
fn pointers(parsed: &PeFile64, file: &[u8], base: u64) -> Result<Option<Vec<u64>>, LoadError> {
    let damaged = |_| LoadError::Damaged("relocations");
    let Some(mut blocks) =
        parsed.data_directories().relocation_blocks(file, &parsed.section_table()).map_err(damaged)?
    else {
        return Ok(None);
    };
    let mut places = Vec::new();
    while let Some(block) = blocks.next().map_err(damaged)? {
        let whole = block.filter(|relocation| relocation.typ == pe::IMAGE_REL_BASED_DIR64);
        places.extend(whole.map(|relocation| base.wrapping_add(relocation.virtual_address.into())));
    }
    places.sort_unstable();
    places.dedup();
    Ok(Some(places))
}

/// x86-64, as a PE file of .NET says it for Windows, Linux, Apple and FreeBSD.
pub(crate) const X86_64_MACHINES: [u16; 4] = [0x8664, 0x8664 ^ 0x7b79, 0x8664 ^ 0x4644, 0x8664 ^ 0xadc4];

/// The memory of a PE file for x86-64 loaded at 0, and its exception directory: start, end and unwind data of each part
/// of a function.
pub(crate) fn unwind_data(file: &[u8]) -> Option<(Vec<Segment>, Vec<[u32; 3]>)> {
    // Code compiled ahead of time for another system than Windows has its x86-64 under another number.
    let parsed = PeFile64::parse(file)
        .ok()
        .filter(|parsed| X86_64_MACHINES.contains(&parsed.nt_headers().file_header.machine.get(LE).0))?;
    let image = Image { segments: segments(&parsed, file, 0).ok()?, ..Image::default() };
    let (rva, size) = parsed.data_directory(pe::IMAGE_DIRECTORY_ENTRY_EXCEPTION)?.address_range();
    let table = image.read(rva.into(), size as usize)?;
    let mut entries: Vec<[u32; 3]> = table
        .as_chunks::<12>()
        .0
        .iter()
        .filter_map(|entry| Some([u32_at(entry, 0)?, u32_at(entry, 4)?, u32_at(entry, 8)?]))
        .collect();
    entries.sort_unstable();
    Some((image.segments, entries))
}

fn segments(parsed: &PeFile64, file: &[u8], base: u64) -> Result<Vec<Segment>, LoadError> {
    let mut segments = Vec::new();
    let mut total = 0_u64;
    for section in parsed.section_table().iter() {
        let raw = section.size_of_raw_data.get(LE);
        let size = match section.virtual_size.get(LE) {
            0 => raw,
            size => size,
        };
        if size == 0 {
            continue;
        }
        total = total.saturating_add(size.into());
        if total > MAX_IMAGE {
            return Err(LoadError::Damaged("section size"));
        }
        let address = base
            .checked_add(section.virtual_address.get(LE).into())
            .filter(|address| address.checked_add(size.into()).is_some())
            .ok_or(LoadError::Damaged("section address"))?;
        let stored = raw.min(size) as usize;
        let mut bytes = if stored == 0 {
            Vec::new()
        } else {
            let offset = section.pointer_to_raw_data.get(LE) as usize;
            offset
                .checked_add(stored)
                .and_then(|end| file.get(offset..end))
                .ok_or(LoadError::Damaged("section data"))?
                .to_vec()
        };
        bytes.resize(size as usize, 0);
        let flags = section.characteristics.get(LE).0;
        segments.push(Segment {
            address,
            bytes,
            executable: flags & pe::IMAGE_SCN_MEM_EXECUTE.0 != 0,
            writable: flags & pe::IMAGE_SCN_MEM_WRITE.0 != 0,
        });
    }
    segments.sort_by_key(|s| s.address);
    let mut neighbors = segments.iter().zip(segments.iter().skip(1));
    if neighbors.any(|(a, b)| b.address - a.address < a.bytes.len() as u64) {
        return Err(LoadError::Damaged("section address"));
    }
    Ok(segments)
}

/// Exported data too: it is dropped from the functions, and code can refer to its name.
fn exports(parsed: &PeFile64, base: u64, budget: &mut usize) -> Result<Vec<Known>, LoadError> {
    let damaged = |_: object::read::Error| LoadError::Damaged("export directory");
    let Some(table) = parsed.export_table().map_err(damaged)? else {
        return Ok(Vec::new());
    };
    let mut names = vec![None; table.addresses().len()];
    for (pointer, index) in table.name_iter() {
        if let Some(slot) = names.get_mut(usize::from(index.0)).filter(|slot| slot.is_none()) {
            *slot = Some(name(table.name_from_pointer(pointer).map_err(damaged)?, budget)?);
        }
    }
    Ok(table
        .addresses()
        .iter()
        .map(|rva| rva.get(LE))
        .zip(names)
        .filter(|&(rva, _)| rva != 0 && !table.is_forward(rva))
        .map(|(rva, name)| Known { address: base.wrapping_add(rva.into()), size: None, name })
        .collect())
}

fn exception_entries(parsed: &PeFile64, image: &Image, base: u64) -> Result<(Vec<Known>, Vec<Range<u64>>), LoadError> {
    let Some(directory) = parsed.data_directory(pe::IMAGE_DIRECTORY_ENTRY_EXCEPTION) else {
        return Ok(Default::default());
    };
    let (rva, size) = directory.address_range();
    let table =
        image.read(base.wrapping_add(rva.into()), size as usize).ok_or(LoadError::Damaged("exception directory"))?;
    if image.arch == Arch::Aarch64 {
        return Ok((a64_exception_entries(table, image, base), Vec::new()));
    }
    let (mut known, mut parts) = (Vec::new(), Vec::new());
    for entry in table.as_chunks::<12>().0 {
        let (Some(begin), Some(end), Some(unwind)) = (u32_at(entry, 0), u32_at(entry, 4), u32_at(entry, 8)) else {
            continue;
        };
        // An odd value points to another entry instead of an `UNWIND_INFO`: this is a part of that function.
        if begin == 0 {
            continue;
        }
        let part = base.wrapping_add(begin.into())..base.wrapping_add(end.into());
        if unwind & 1 != 0 {
            parts.push(part);
            continue;
        }
        let info = image.read(base.wrapping_add(unwind.into()), 1).and_then(<[u8]>::first);
        if info.is_some_and(|byte| (byte >> 3) & UNW_FLAG_CHAININFO != 0) {
            parts.push(part);
            continue;
        }
        known.push(Known {
            address: base.wrapping_add(begin.into()),
            size: end.checked_sub(begin).map(u64::from),
            name: None,
        });
    }
    Ok((known, parts))
}

/// An entry of AArch64 is the start and either the unwind data packed into a word or where it lies.
fn a64_exception_entries(table: &[u8], image: &Image, base: u64) -> Vec<Known> {
    let mut known = Vec::new();
    for entry in table.as_chunks::<8>().0 {
        let (Some(begin), Some(data)) = (u32_at(entry, 0), u32_at(entry, 4)) else {
            continue;
        };
        if begin == 0 {
            continue;
        }
        // In instructions.
        let length = match data & 3 {
            0 => image
                .read(base.wrapping_add(data.into()), 4)
                .and_then(|header| u32_at(header, 0))
                .map(|header| header & 0x3_ffff),
            1 => Some((data >> 2) & 0x7ff),
            // 2 is a part of a function that has no prolog of its own, 3 is not used.
            _ => continue,
        };
        known.push(Known {
            address: base.wrapping_add(begin.into()),
            size: length.map(|length| u64::from(length) * 4),
            name: None,
        });
    }
    known
}

/// The name for each slot of the import address table.
fn imports(parsed: &PeFile64, base: u64, budget: &mut usize) -> Result<BTreeMap<u64, String>, LoadError> {
    let damaged = |_: object::read::Error| LoadError::Damaged("import table");
    let mut slots = BTreeMap::new();
    let Some(table) = parsed.import_table().map_err(damaged)? else {
        return Ok(slots);
    };
    let mut descriptors = table.descriptors().map_err(damaged)?;
    while let Some(descriptor) = descriptors.next().map_err(damaged)? {
        let first = descriptor.first_thunk.get(LE);
        // Some linkers write no lookup table. The address table then holds the same before the image is bound.
        let lookup = match descriptor.original_first_thunk.get(LE) {
            0 => first,
            lookup => lookup,
        };
        let mut thunks = table.thunks(lookup).map_err(damaged)?;
        let mut slot = base.wrapping_add(first.into());
        while let Some(thunk) = thunks.next::<pe::ImageNtHeaders64>().map_err(damaged)? {
            let import = match table.import::<pe::ImageNtHeaders64>(thunk).map_err(damaged)? {
                Import::Name(_, symbol) => name(symbol, budget)?,
                Import::Ordinal(ordinal) => {
                    let library = table.name(descriptor.name.get(LE)).map_err(damaged)?;
                    format!("{}#{ordinal}", name(library, budget)?)
                }
            };
            slots.insert(slot, import);
            slot = slot.wrapping_add(8);
        }
    }
    Ok(slots)
}

/// Every jump in code through a slot that is an import: `jmp [rip+slot]`, or the three instructions of AArch64. The
/// bytes name the slot exactly, so they are searched for without decoding the code.
fn thunks(arch: Arch, segments: &[Segment], slots: &BTreeMap<u64, String>) -> Vec<(u64, String)> {
    let mut thunks = Vec::new();
    for segment in segments.iter().filter(|s| s.executable) {
        if arch == Arch::Aarch64 {
            thunks.extend(a64_stubs(segment.address, &segment.bytes, slots));
            continue;
        }
        for (at, window) in segment.bytes.windows(6).enumerate() {
            let &[0xff, 0x25, a, b, c, d] = window else {
                continue;
            };
            let address = segment.address.wrapping_add(at as u64);
            let slot = address.wrapping_add(6).wrapping_add_signed(i32::from_le_bytes([a, b, c, d]).into());
            if let Some(name) = slots.get(&slot) {
                thunks.push((address, name.clone()));
            }
        }
    }
    thunks
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Function;

    const BASE: u64 = 0x1_4000_0000;

    fn put(file: &mut [u8], at: usize, bytes: &[u8]) {
        file[at..at + bytes.len()].copy_from_slice(bytes);
    }

    fn put32(file: &mut [u8], at: usize, values: &[u32]) {
        for (i, value) in values.iter().enumerate() {
            put(file, at + 4 * i, &value.to_le_bytes());
        }
    }

    /// `.text` at RVA 0x1000 (file 0x200), `.rdata` at RVA 0x2000 (file 0x400).
    fn image() -> Vec<u8> {
        let mut file = vec![0; 0x600];
        let f = &mut file;
        put(f, 0, b"MZ");
        put32(f, 0x3c, &[0x40]);
        put(f, 0x40, b"PE\0\0");
        put(f, 0x44, &[0x64, 0x86, 2, 0]);
        put(f, 0x54, &[0xf0, 0, 0x22, 0]);
        put(f, 0x58, &[0x0b, 0x02]);
        put32(f, 0x68, &[0x1010]);
        put(f, 0x70, &BASE.to_le_bytes());
        put32(f, 0x78, &[0x1000, 0x200]);
        put32(f, 0xc4, &[16]);
        // Data directories: exports, imports, resources, exceptions.
        put32(f, 0xc8, &[0x2000, 0x39, 0x2040, 40, 0, 0, 0x20b0, 24]);
        put(f, 0x148, b".text");
        put32(f, 0x150, &[0x40, 0x1000, 0x200, 0x200]);
        put32(f, 0x16c, &[0x6000_0020]);
        put(f, 0x170, b".rdata");
        put32(f, 0x178, &[0x200, 0x2000, 0x200, 0x400]);
        put32(f, 0x194, &[0x4000_0040]);

        for at in [0x200, 0x210, 0x218] {
            put(f, at, &[0xc3]);
        }
        // jmp [rip+0x105a], the slot at 0x2080.
        put(f, 0x220, &[0xff, 0x25, 0x5a, 0x10, 0, 0]);

        put32(f, 0x410, &[1, 1, 1, 0x2028, 0x202c, 0x2030]);
        put32(f, 0x428, &[0x1000, 0x2032]);
        put(f, 0x432, b"kernel\0");

        put32(f, 0x440, &[0x2070, 0, 0, 0x2090, 0x2080]);
        put32(f, 0x470, &[0x2098]);
        put32(f, 0x480, &[0x2098]);
        put(f, 0x490, b"a.dll\0");
        put(f, 0x49a, b"memcpy\0");

        put32(f, 0x4b0, &[0x1010, 0x1018, 0x20d0, 0x1018, 0x1020, 0x20d4]);
        put(f, 0x4d0, &[0x01]);
        put(f, 0x4d4, &[0x21]);
        file
    }

    #[test]
    fn the_folder_of_a_build_on_a_symbol_server() {
        let guid = [0x08, 0x81, 0xa7, 0xaa, 0x26, 0x0e, 0x89, 0xd1, 0x6d, 0x5d, 0xac, 0x94, 0xf1, 0x72, 0x41, 0xd0];
        assert_eq!(server_key(&guid, 1), "AAA781080E26D1896D5DAC94F17241D01");
        assert_eq!(server_key(&guid, 0x1f), "AAA781080E26D1896D5DAC94F17241D01F");
    }

    #[test]
    fn loads_functions_and_names() {
        let loaded = load(&image(), None).unwrap();
        let segments: Vec<_> =
            loaded.segments.iter().map(|s| (s.address, s.bytes.len(), s.executable, s.writable)).collect();
        assert_eq!(segments, [(BASE + 0x1000, 0x40, true, false), (BASE + 0x2000, 0x200, false, false)]);
        assert_eq!(
            loaded.functions,
            [
                Function { address: BASE + 0x1000, size: 0x10, name: Some("kernel".to_owned()) },
                Function { address: BASE + 0x1010, size: 8, name: None },
            ]
        );
        assert_eq!(
            loaded.names.into_iter().collect::<Vec<_>>(),
            [
                (BASE + 0x1000, "kernel".to_owned()),
                (BASE + 0x1020, "memcpy".to_owned()),
                (BASE + 0x2080, "memcpy".to_owned()),
            ]
        );
    }

    #[test]
    fn names_an_import_by_ordinal_after_its_library() {
        let mut file = image();
        put(&mut file, 0x470, &0x8000_0000_0000_0007_u64.to_le_bytes());
        let loaded = load(&file, None).unwrap();
        assert_eq!(loaded.name_at(BASE + 0x2080), Some("a.dll#7"));
    }

    #[test]
    fn loads_aarch64() {
        let mut file = image();
        put(&mut file, 0x44, &[0x64, 0xaa]);
        // adrp x16; ldr x16, [x16, #0x80]; br x16: the slot at 0x2080.
        put32(&mut file, 0x220, &[0xb000_0010, 0xf940_4210, 0xd61f_0200]);
        // Packed with 4 instructions, unpacked at 0x20d0 with 2, and a part that is no function.
        put32(&mut file, 0x4b0, &[0x1000, 1 | 4 << 2, 0x1010, 0x20d0, 0x1018, 2 | 1 << 2]);
        put32(&mut file, 0x4d0, &[2]);
        let loaded = load(&file, None).unwrap();
        assert_eq!(loaded.arch, Arch::Aarch64);
        assert_eq!(
            loaded.functions,
            [
                Function { address: BASE + 0x1000, size: 0x10, name: Some("kernel".to_owned()) },
                Function { address: BASE + 0x1010, size: 8, name: None },
            ]
        );
        assert_eq!(loaded.name_at(BASE + 0x1020), Some("memcpy"));
    }

    #[test]
    fn rejects_damage() {
        assert_eq!(load(&image()[..0x100], None), Err(LoadError::Damaged("PE headers")));
        assert_eq!(load(&image()[..0x300], None), Err(LoadError::Damaged("section data")));

        let mut file = image();
        put32(&mut file, 0x178, &[0xffff_0000]);
        assert_eq!(load(&file, None), Err(LoadError::Damaged("section size")));

        let mut file = image();
        put32(&mut file, 0x17c, &[0x1000]);
        assert_eq!(load(&file, None), Err(LoadError::Damaged("section address")));

        let mut file = image();
        put32(&mut file, 0xe4, &[0x1000]);
        assert_eq!(load(&file, None), Err(LoadError::Damaged("exception directory")));
    }
}
