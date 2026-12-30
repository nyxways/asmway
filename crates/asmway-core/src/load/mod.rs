//! From the bytes of a file to an `Image`.

mod archive;
pub(crate) mod class;
mod codeview_types;
mod coff_lines;
mod dotnet;
mod dwarf;
mod dwarf_types;
mod dxil;
pub(crate) mod eh_frame;
mod elf;
mod hidden;
mod managed;
mod msf;
mod object_file;
mod pdb;
mod pdb_lines;
mod pdb_types;
pub(crate) mod pe;
mod spirv;
mod wasm;
mod zip;

use std::collections::BTreeMap;

use crate::model::{Arch, Function, Image, Lines, Segment, Variable};
use crate::parallel::both;
use crate::types::Types;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadError {
    /// Not a format that is read here.
    Format,
    /// An archive without a function in it, such as the `.rlib` of a crate that only has generic ones.
    NoCode,
    /// An instruction set that is not read here.
    Machine,
    /// Cut off or wrong inside. What was being read.
    Damaged(&'static str),
    /// The debug file is of another build.
    OtherBuild,
}

/// A function as one source of a file knows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Known {
    pub address: u64,
    pub size: Option<u64>,
    pub name: Option<String>,
}

/// Programs that are only loaded where they want to be start here or higher, and numbers that are no address are mostly lower.
pub(crate) const LOWEST_FIXED: u64 = 0x40_0000;
/// The most bytes of symbol names. Many entries of a damaged table can name the same long string.
const MAX_NAMES: usize = 1 << 26;

fn name(bytes: &[u8], budget: &mut usize) -> Result<String, LoadError> {
    *budget = budget.checked_sub(bytes.len().saturating_add(1)).ok_or(LoadError::Damaged("symbol names"))?;
    Ok(String::from_utf8_lossy(bytes).into_owned())
}

/// Which file of debug information belongs to a program, as symbol servers name it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DebugId {
    /// Of the file, without a folder. It has only letters and digits of ASCII and `._-+`.
    pub name: String,
    /// Of this one build.
    pub key: String,
    /// Of an ELF file, whose debug information is a file of debuginfod and not a PDB.
    pub of_elf: bool,
}

/// `None`: not a PE file that names a PDB, or an ELF file with a build id.
#[must_use]
pub fn debug_id(file: &[u8]) -> Option<DebugId> {
    match kind(file) {
        Ok(Kind::Pe) => pe::debug_id(file),
        Ok(Kind::Elf) => elf::debug_id(file),
        _ => None,
    }
}

/// `debug` is the bytes of the PDB that belongs to a PE file, or of the debug file of an ELF file.
///
/// # Errors
/// When `file` or `debug` cannot be read.
pub fn load(file: &[u8], debug: Option<&[u8]>) -> Result<Image, LoadError> {
    match kind(file)? {
        Kind::Pe => pe::load(file, debug),
        Kind::Elf => elf::load(file, debug),
        Kind::Object => object_file::load(file, object_file::BASE).map(|(image, _)| image),
        Kind::Archive => archive::load(file),
        Kind::Wasm => wasm::load(file),
        Kind::Dxil => dxil::load(file).map(|(image, _)| image),
        Kind::Spirv => spirv::load(file).map(|(image, _)| image),
        Kind::Class => class::load_class(file).map(|(image, _)| image),
        Kind::Jar => class::load_jar(file).map(|(image, _)| image),
        Kind::Dotnet => dotnet::load(file, debug).map(|(image, _)| image),
    }
}

/// The source of the code of `image`, which `load` gave for the same bytes. Empty without debug information.
///
/// # Errors
/// When the debug information is damaged.
pub fn lines(file: &[u8], debug: Option<&[u8]>, image: &Image) -> Result<Lines, LoadError> {
    match (kind(file)?, debug) {
        (Kind::Pe, Some(debug)) => pdb_lines::lines(debug, image.base),
        (Kind::Wasm, _) => dwarf::wasm_lines(file, image),
        (Kind::Dxil, _) => dxil::load(file).map(|(_, lines)| lines),
        (Kind::Spirv, _) => spirv::load(file).map(|(_, lines)| lines),
        (Kind::Pe, _) => Ok(Lines::default()),
        (Kind::Archive, _) => archive::lines(file),
        (Kind::Object, _) => object_lines(file, image),
        (Kind::Elf, _) => dwarf::lines(file, image),
        (Kind::Class, _) => class::load_class(file).map(|(_, lines)| lines),
        (Kind::Jar, _) => class::load_jar(file).map(|(_, lines)| lines),
        (Kind::Dotnet, _) => dotnet::load(file, debug).map(|(_, lines)| lines),
    }
}

/// The types and the variables of `image`, which `load` gave for the same bytes. Empty without debug information.
///
/// # Errors
/// When the debug information is damaged.
pub fn types(file: &[u8], debug: Option<&[u8]>, image: &Image) -> Result<Types, LoadError> {
    match (kind(file)?, debug) {
        (Kind::Pe, Some(debug)) => pdb_types(debug, image.base, image.arch),
        (Kind::Pe, None) => Ok(Types::default()),
        (Kind::Wasm, _) => match image.segments.first() {
            Some(code) => dwarf_types::types(&dwarf::wasm_sections(file)?, image, code.address),
            None => Ok(Types::default()),
        },
        (Kind::Archive, _) => archive::types(file),
        (Kind::Object, _) => object_types(file, image),
        (Kind::Elf, _) => elf_types(file, image),
        (Kind::Class | Kind::Jar | Kind::Dotnet | Kind::Dxil | Kind::Spirv, _) => Ok(Types::default()),
    }
}

fn pdb_types(debug: &[u8], base: u64, arch: Arch) -> Result<Types, LoadError> {
    pdb_types::types(debug, base, arch).ok_or(LoadError::Damaged("PDB debug information"))
}

/// What `load`, `lines` and `types` give for one build.
#[derive(Debug, PartialEq, Eq)]
pub struct Loaded {
    pub image: Image,
    pub lines: Result<Lines, LoadError>,
    /// `None`: not asked for.
    pub types: Option<Result<Types, LoadError>>,
}

/// The parts of a build, read at the same time as far as none needs another.
///
/// # Errors
/// When `file` cannot be read, or when `debug` has no functions that can be.
pub fn parts(file: &[u8], debug: Option<&[u8]>, with_types: bool) -> Result<Loaded, LoadError> {
    if let (Kind::Pe, Some(debug)) = (kind(file)?, debug) {
        // A PDB needs only this of the image.
        let (base, arch) = pe::head(file)?;
        let types = || with_types.then(|| pdb_types(debug, base, arch));
        let ((image, lines), types) =
            both(|| both(|| pe::load(file, Some(debug)), || pdb_lines::lines(debug, base)), types);
        return Ok(Loaded { image: image?, lines, types });
    }
    let managed = match kind(file)? {
        Kind::Class => Some(class::load_class(file)?),
        Kind::Jar => Some(class::load_jar(file)?),
        Kind::Dotnet => Some(dotnet::load(file, debug)?),
        _ => None,
    };
    // Both come from one reading there.
    if let Some((image, lines)) = managed {
        return Ok(Loaded { image, lines: Ok(lines), types: with_types.then(|| Ok(Types::default())) });
    }
    let image = load(file, debug)?;
    let of_types = || with_types.then(|| types(file, debug, &image));
    let (lines, types) = both(|| lines(file, debug, &image), of_types);
    Ok(Loaded { image, lines, types })
}

fn object_types(file: &[u8], image: &Image) -> Result<Types, LoadError> {
    if file.starts_with(b"\x7fELF") { elf_types(file, image) } else { coff_lines::types(file, image) }
}

fn elf_types(file: &[u8], image: &Image) -> Result<Types, LoadError> {
    match dwarf::sections(file, image)? {
        Some(sections) => dwarf_types::types(&sections, image, 0),
        None => Ok(Types::default()),
    }
}

fn object_lines(file: &[u8], image: &Image) -> Result<Lines, LoadError> {
    if file.starts_with(b"\x7fELF") { dwarf::lines(file, image) } else { coff_lines::lines(file, image) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Pe,
    Elf,
    Object,
    /// Object files in one file: `.rlib`, `.lib`, `.a`.
    Archive,
    Wasm,
    Class,
    Jar,
    /// A PE file with CIL.
    Dotnet,
    /// What `dxc -dumpbin` writes of a shader.
    Dxil,
    /// A SPIR-V module.
    Spirv,
}

/// The machines that are read, as COFF and PE number them and as ELF does.
const COFF_MACHINES: [u16; 2] = [0x8664, 0xaa64];
const ELF_MACHINES: [u16; 2] = [62, 183];

fn kind(file: &[u8]) -> Result<Kind, LoadError> {
    if dxil::is_dxil(file) {
        return Ok(Kind::Dxil);
    }
    if spirv::is_spirv(file) {
        return Ok(Kind::Spirv);
    }
    if file.starts_with(b"\0asm") {
        return Ok(Kind::Wasm);
    }
    // A fat file of macOS starts the same way, with a small count where this has the version.
    if file.starts_with(&[0xca, 0xfe, 0xba, 0xbe]) && file.get(7).is_some_and(|&version| version >= 45) {
        return Ok(Kind::Class);
    }
    if file.starts_with(b"PK\x03\x04") {
        return Ok(Kind::Jar);
    }
    if file.starts_with(b"!<arch>\n") {
        return Ok(Kind::Archive);
    }
    if file.starts_with(b"MZ") {
        let header = u32_at(file, 0x3c)
            .and_then(|at| file.get(usize::try_from(at).ok()?..))
            .filter(|header| header.starts_with(b"PE\0\0"))
            .ok_or(LoadError::Format)?;
        // It can say any machine, also i386 where it runs on all of them.
        if dotnet::is_managed(file) {
            return Ok(Kind::Dotnet);
        }
        return supported(u16_at(header, 4), COFF_MACHINES, Kind::Pe, "PE header");
    }
    if file.starts_with(b"\x7fELF") {
        // Big-endian.
        if file.get(5) == Some(&2) {
            return Err(LoadError::Machine);
        }
        let kind = match u16_at(file, 16) {
            Some(1) => Kind::Object,
            Some(2 | 3) => Kind::Elf,
            Some(_) => return Err(LoadError::Format),
            None => return Err(LoadError::Damaged("ELF header")),
        };
        return supported(u16_at(file, 18), ELF_MACHINES, kind, "ELF header");
    }
    match u16_at(file, 0) {
        Some(machine) if COFF_MACHINES.contains(&machine) => Ok(Kind::Object),
        // i386, ARM, ARM64EC.
        Some(0x014c | 0x01c4 | 0xa641) => Err(LoadError::Machine),
        Some(0) if is_bigobj(file) => supported(u16_at(file, 6), COFF_MACHINES, Kind::Object, "COFF header"),
        _ => Err(LoadError::Format),
    }
}

fn supported(machine: Option<u16>, wanted: [u16; 2], kind: Kind, what: &'static str) -> Result<Kind, LoadError> {
    match machine {
        Some(machine) if wanted.contains(&machine) => Ok(kind),
        Some(_) => Err(LoadError::Machine),
        None => Err(LoadError::Damaged(what)),
    }
}

fn is_bigobj(file: &[u8]) -> bool {
    u16_at(file, 2) == Some(0xffff)
        && u16_at(file, 4).is_some_and(|version| version >= 2)
        && file.get(12..28) == Some(object::pe::ANON_OBJECT_HEADER_BIGOBJ_CLASS_ID.0.as_slice())
}

fn u16_at(bytes: &[u8], at: usize) -> Option<u16> {
    bytes.get(at..)?.first_chunk().map(|b| u16::from_le_bytes(*b))
}

fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    bytes.get(at..)?.first_chunk().map(|b| u32::from_le_bytes(*b))
}

/// The signed 21-bit immediate of an AArch64 `adr` or `adrp`.
fn adr_immediate(word: u32) -> i64 {
    let bits = ((word >> 5) & 0x7_ffff) << 2 | ((word >> 29) & 3);
    i64::from((bits << 11).cast_signed() >> 11)
}

/// The stubs of AArch64 code that jump through a slot with a name, each with that name:
/// `adrp x16, slot; ldr x17, [x16, #low]; br x17`, in ELF with an `add` before the jump and perhaps a `bti c` first.
/// `address` is that of `code`, a multiple of 4.
fn a64_stubs(address: u64, code: &[u8], slots: &BTreeMap<u64, String>) -> Vec<(u64, String)> {
    let words: Vec<u32> = code.as_chunks::<4>().0.iter().map(|word| u32::from_le_bytes(*word)).collect();
    let mut stubs = Vec::new();
    for (at, window) in words.windows(3).enumerate() {
        let &[page, load, third] = window else {
            continue;
        };
        let is_adrp = page & 0x9f00_0000 == 0x9000_0000;
        let is_load = load & 0xffc0_0000 == 0xf940_0000 && (load >> 5) & 31 == page & 31;
        if !is_adrp || !is_load {
            continue;
        }
        let jump = 0xd61f_0000 | (load & 31) << 5;
        // ELF also leaves the address of the slot in a register, for the lazy binder.
        let added = third & 0xffc0_0000 == 0x9100_0000 && words.get(at + 3) == Some(&jump);
        if third != jump && !added {
            continue;
        }
        let pc = address.wrapping_add(at as u64 * 4);
        let slot = (pc & !0xfff)
            .wrapping_add_signed(adr_immediate(page) << 12)
            .wrapping_add(u64::from((load >> 10) & 0xfff) * 8);
        let Some(name) = slots.get(&slot) else {
            continue;
        };
        let landing = at.checked_sub(1).and_then(|at| words.get(at)) == Some(&0xd503_245f);
        stubs.push((if landing { pc.wrapping_sub(4) } else { pc }, name.clone()));
    }
    stubs
}

/// One function for each address that any list knows in an executable segment, sorted. An earlier list wins over a
/// later one for the name and for the size. `segments` are sorted by address, without overlap.
pub(crate) fn functions(segments: &[Segment], lists: &[Vec<Known>]) -> Vec<Function> {
    let mut merged: BTreeMap<u64, (Option<u64>, Option<&str>)> = BTreeMap::new();
    for known in lists.iter().flatten() {
        let (size, name) = merged.entry(known.address).or_default();
        *size = size.or(known.size.filter(|&size| size > 0));
        *name = name.or(known.name.as_deref().filter(|name| !name.is_empty()));
    }
    let in_code = merged
        .into_iter()
        .filter_map(|(address, (size, name))| Some((address, executable_end(segments, address)?, size, name)))
        .collect::<Vec<_>>();
    let next = in_code.iter().skip(1).map(|f| Some(f.0)).chain([None]);
    in_code
        .iter()
        .zip(next)
        .map(|(&(address, end, size, name), next)| {
            let room = end - address;
            Function {
                address,
                size: size.unwrap_or_else(|| next.map_or(room, |next| next - address)).min(room),
                name: name.map(str::to_owned),
            }
        })
        .collect()
}

/// The data that any list knows, one for each address. An earlier list wins over a later one, for the name and for the size.
fn variables(segments: &[Segment], lists: &[Vec<Known>]) -> Vec<Variable> {
    let mut merged: BTreeMap<u64, (Option<u64>, Option<&str>)> = BTreeMap::new();
    for known in lists.iter().flatten() {
        let (size, name) = merged.entry(known.address).or_default();
        *size = size.or(known.size.filter(|&size| size > 0));
        *name = name.or(known.name.as_deref().filter(|name| !name.is_empty()));
    }
    let mut found = Vec::new();
    for segment in segments.iter().filter(|segment| !segment.executable) {
        let end = segment.address.saturating_add(segment.bytes.len() as u64);
        let first = found.len();
        for (&address, &(size, name)) in merged.range(segment.address..end) {
            let Some(name) = name else { continue };
            found.push(Variable { address, size: size.map(|size| size.min(end - address)), name: name.to_owned() });
        }
        // Compilers give each variable of an object file a section of its own.
        if let Some([only]) = found.get_mut(first..)
            && only.address == segment.address
        {
            only.size = only.size.or(Some(end - only.address));
        }
    }
    found
}

/// Writes an address where the loader would. `false`: no segment has the 8 bytes.
fn put(segments: &mut [Segment], place: u64, value: u64) -> bool {
    let at = segments.partition_point(|s| s.address <= place).checked_sub(1);
    let Some(segment) = at.and_then(|at| segments.get_mut(at)) else { return false };
    let bytes = usize::try_from(place - segment.address).ok().and_then(|start| segment.bytes.get_mut(start..));
    let Some(field) = bytes.and_then(<[u8]>::first_chunk_mut) else { return false };
    *field = value.to_le_bytes();
    true
}

/// The places in the data of a file that is only loaded where it wants to be, which has no list of them: each 8 bytes that
/// are the address of a function or a variable.
fn fixed_pointers(segments: &[Segment], functions: &[Function], variables: &[Variable]) -> Vec<u64> {
    let known = |address: u64| {
        functions.binary_search_by_key(&address, |f| f.address).is_ok()
            || variables.binary_search_by_key(&address, |v| v.address).is_ok()
    };
    let mut places = Vec::new();
    for segment in segments.iter().filter(|segment| !segment.executable && segment.address.is_multiple_of(8)) {
        for (at, bytes) in segment.bytes.as_chunks::<8>().0.iter().enumerate() {
            let value = u64::from_le_bytes(*bytes);
            if value >= LOWEST_FIXED && known(value) {
                places.push(segment.address.wrapping_add(at as u64 * 8));
            }
        }
    }
    places
}

/// The end of the executable segment that holds `address`.
fn executable_end(segments: &[Segment], address: u64) -> Option<u64> {
    let at = segments.partition_point(|s| s.address <= address).checked_sub(1)?;
    let segment = segments.get(at).filter(|s| s.executable)?;
    let end = segment.address.saturating_add(segment.bytes.len() as u64);
    (address < end).then_some(end)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn segment(address: u64, len: usize, executable: bool) -> Segment {
        Segment { address, bytes: vec![0; len], executable, writable: false }
    }

    fn known(address: u64, size: Option<u64>, name: Option<&str>) -> Known {
        Known { address, size, name: name.map(str::to_owned) }
    }

    fn function(address: u64, size: u64, name: Option<&str>) -> Function {
        Function { address, size, name: name.map(str::to_owned) }
    }

    #[test]
    fn merges_lists() {
        let segments = [segment(0x1000, 0x100, true), segment(0x2000, 0x100, false), segment(0x3000, 0x10, true)];
        let first = vec![known(0x1040, None, None), known(0x1000, None, Some("a")), known(0x2000, None, Some("data"))];
        let second = vec![
            known(0x1000, Some(0x20), Some("b")),
            known(0x1040, None, Some("c")),
            known(0x3000, Some(0x100), None),
            known(0x0fff, None, None),
            known(0x1100, None, None),
        ];
        assert_eq!(
            functions(&segments, &[first, second]),
            [function(0x1000, 0x20, Some("a")), function(0x1040, 0xc0, Some("c")), function(0x3000, 0x10, None)]
        );
    }

    #[test]
    fn variables_are_in_data_and_end_with_it() {
        let segments = [segment(0x1000, 0x10, true), segment(0x2000, 0x20, false), segment(0x3000, 0x10, false)];
        let list = vec![
            known(0x1000, None, Some("code")),
            known(0x2000, Some(8), Some("a")),
            known(0x2008, None, Some("b")),
            known(0x2018, Some(0x100), Some("c")),
            known(0x201c, None, None),
            known(0x3000, None, Some("alone")),
        ];
        let found: Vec<_> = variables(&segments, &[list]).into_iter().map(|v| (v.address, v.size, v.name)).collect();
        let one = |address, size, name: &str| (address, size, name.to_owned());
        assert_eq!(
            found,
            [
                one(0x2000, Some(8), "a"),
                one(0x2008, None, "b"),
                one(0x2018, Some(8), "c"),
                one(0x3000, Some(0x10), "alone")
            ]
        );
    }

    #[test]
    fn pointers_of_a_program_at_a_fixed_address() {
        let mut data = segment(0x40_2000, 0x20, false);
        data.bytes[8..16].copy_from_slice(&0x40_1000_u64.to_le_bytes());
        data.bytes[16..24].copy_from_slice(&0x40_1001_u64.to_le_bytes());
        let functions = [function(0x40_1000, 4, None)];
        assert_eq!(fixed_pointers(&[data], &functions, &[]), [0x40_2008]);
    }

    #[test]
    fn missing_size_runs_to_the_next_function() {
        let list = vec![known(0x1010, None, None), known(0x1000, Some(0), None)];
        assert_eq!(
            functions(&[segment(0x1000, 0x20, true)], &[list]),
            [function(0x1000, 0x10, None), function(0x1010, 0x10, None)]
        );
    }

    #[test]
    fn recognizes_formats() {
        let mut elf = [0; 20];
        elf[..4].copy_from_slice(b"\x7fELF");
        elf[5] = 1;
        elf[16] = 1;
        elf[18] = 62;
        assert_eq!(kind(&elf), Ok(Kind::Object));
        elf[16] = 3;
        assert_eq!(kind(&elf), Ok(Kind::Elf));
        elf[18] = 183;
        assert_eq!(kind(&elf), Ok(Kind::Elf));
        // RISC-V.
        elf[18] = 243;
        assert_eq!(kind(&elf), Err(LoadError::Machine));
        assert_eq!(kind(&elf[..17]), Err(LoadError::Damaged("ELF header")));
        assert_eq!(kind(&[0x64, 0x86]), Ok(Kind::Object));
        assert_eq!(kind(&[0x64, 0xaa]), Ok(Kind::Object));
        assert_eq!(kind(&[0x41, 0xa6]), Err(LoadError::Machine));
        assert_eq!(kind(&[0x4c, 0x01]), Err(LoadError::Machine));

        let mut bigobj = [0; 56];
        bigobj[2..4].copy_from_slice(&[0xff, 0xff]);
        bigobj[4] = 2;
        bigobj[6..8].copy_from_slice(&[0x64, 0x86]);
        bigobj[12..28].copy_from_slice(&object::pe::ANON_OBJECT_HEADER_BIGOBJ_CLASS_ID.0);
        assert_eq!(kind(&bigobj), Ok(Kind::Object));
        // A short import library member starts the same way.
        bigobj[4] = 0;
        assert_eq!(kind(&bigobj), Err(LoadError::Format));
    }

    #[test]
    fn rejects_other_bytes() {
        assert_eq!(load(b"", None), Err(LoadError::Format));
        assert_eq!(load(b"MZ", None), Err(LoadError::Format));
        let mut mz = [0; 0x40];
        mz[..2].copy_from_slice(b"MZ");
        mz[0x3c..].copy_from_slice(&[0xff; 4]);
        assert_eq!(load(&mz, None), Err(LoadError::Format));
    }
}
