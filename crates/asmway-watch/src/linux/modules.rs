//! The files that a program has in memory.

use std::fs::{self, File};
use std::os::unix::fs::FileExt;
use std::path::PathBuf;

use libc::pid_t;

use crate::Module;
use crate::policy::PAGE;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Mapping {
    pub(super) start: u64,
    pub(super) end: u64,
    executable: bool,
    /// Of its start in the file.
    offset: u64,
    /// Empty for memory without a file.
    name: String,
}

/// The memory of the process. Empty when it is gone.
pub(super) fn mappings(process: pid_t) -> Vec<Mapping> {
    let text = fs::read(format!("/proc/{process}/maps")).unwrap_or_default();
    String::from_utf8_lossy(&text).lines().filter_map(mapping).collect()
}

/// Such as `7f00-8f00 r-xp 00001000 08:01 1234    /usr/lib/a b.so`.
fn mapping(line: &str) -> Option<Mapping> {
    let mut rest = line;
    let mut word = || {
        let (word, after) = rest.split_once(' ').unwrap_or((rest, ""));
        rest = after;
        word
    };
    let (range, rights, offset, _device, _node) = (word(), word(), word(), word(), word());
    let (start, end) = range.split_once('-')?;
    let number = |text| u64::from_str_radix(text, 16).ok();
    Some(Mapping {
        start: number(start)?,
        end: number(end)?,
        executable: rights.contains('x'),
        offset: number(offset)?,
        name: rest.trim_start().to_owned(),
    })
}

/// The files with code, each from where its address 0 is.
pub(super) fn modules(mappings: &[Mapping]) -> Vec<Module> {
    modules_with(mappings, |path| {
        let mut start = vec![0; PAGE as usize];
        let read = File::open(path).and_then(|file| file.read_at(&mut start, 0)).unwrap_or_default();
        start.truncate(read);
        start
    })
}

fn modules_with(mappings: &[Mapping], start_of: impl Fn(&str) -> Vec<u8>) -> Vec<Module> {
    // Each time that a file is loaded: its first part, where its last one ends and whether one has code.
    // WHY: other mappings can be between the parts of one, as between the sections of a .NET assembly.
    let mut loads: Vec<(&Mapping, u64, bool)> = Vec::new();
    for mapping in mappings {
        // WHY: a memory file holds code that is made while the program runs, as that of .NET: its parts lie far apart, and
        // there is no file to read of it.
        if mapping.name.is_empty() || mapping.name.starts_with("/memfd:") {
            continue;
        }
        match loads.iter_mut().rev().find(|(first, ..)| first.name == mapping.name) {
            // Its start is mapped again, not to run, where it is loaded again. The code of a .NET assembly can be mapped
            // from the offset 0 too.
            Some((_, end, code)) if mapping.offset != 0 || mapping.executable => {
                *end = mapping.end;
                *code |= mapping.executable;
            }
            _ => loads.push((mapping, mapping.end, mapping.executable)),
        }
    }
    let mut found = Vec::new();
    for (first, end, code) in loads {
        if !code {
            continue;
        }
        let wanted = address_of(&start_of(&first.name), first.offset).unwrap_or(first.offset);
        let base = first.start.saturating_sub(wanted);
        found.push(Module { path: PathBuf::from(&first.name), base, size: end - base });
    }
    found
}

/// The address that the ELF file wants for the page at this offset.
fn address_of(file: &[u8], page: u64) -> Option<u64> {
    const LOAD: u32 = 1;
    let half = |at: usize| Some(usize::from(u16::from_le_bytes(*file.get(at..)?.first_chunk()?)));
    let word = |at: usize| Some(u64::from_le_bytes(*file.get(at..)?.first_chunk()?));
    if !file.starts_with(b"\x7fELF\x02\x01") {
        return None;
    }
    let (table, size, count) = (usize::try_from(word(32)?).ok()?, half(54)?, half(56)?);
    (0..count).find_map(|index| {
        let header = table.checked_add(index * size)?;
        let kind = u32::from_le_bytes(*file.get(header..)?.first_chunk()?);
        let (offset, address) = (word(header.checked_add(8)?)?, word(header.checked_add(16)?)?);
        (kind == LOAD && offset - offset % PAGE == page).then_some(address - address % PAGE)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_of_the_system() {
        let line = "7f01000-7f02000 r-xp 00001000 08:01 1234                       /usr/lib/a b.so";
        let expected = Mapping {
            start: 0x7f0_1000,
            end: 0x7f0_2000,
            executable: true,
            offset: 0x1000,
            name: "/usr/lib/a b.so".to_owned(),
        };
        assert_eq!(mapping(line), Some(expected));
        assert_eq!(mapping("7f02000-7f03000 rw-p 00000000 00:00 0").map(|m| m.name), Some(String::new()));
        assert_eq!(mapping(""), None);
        assert_eq!(mapping("x-y r"), None);
    }

    /// The program headers of an ELF file with a part for each (offset, address).
    fn elf(parts: &[(u64, u64)]) -> Vec<u8> {
        let mut file = b"\x7fELF\x02\x01".to_vec();
        file.resize(64, 0);
        file[32] = 64;
        file[54] = 56;
        file[56] = parts.len() as u8;
        for (offset, address) in parts {
            file.extend([1, 0, 0, 0, 5, 0, 0, 0]);
            file.extend(offset.to_le_bytes());
            file.extend(address.to_le_bytes());
            file.resize(file.len() + 32, 0);
        }
        file
    }

    #[test]
    fn a_file_starts_where_its_address_0_is() {
        let part = |start, end, executable, offset, name: &str| Mapping {
            start,
            end,
            executable,
            offset,
            name: name.to_owned(),
        };
        let mappings = [
            part(0x40_0000, 0x40_1000, false, 0, "/fixed"),
            part(0x40_1000, 0x40_3000, true, 0x1000, "/fixed"),
            part(0x7000_0000, 0x7000_1000, false, 0, "/moved"),
            part(0x7000_2000, 0x7000_3000, true, 0x1000, "/moved"),
            part(0x8000_0000, 0x8000_1000, false, 0, "/data"),
            part(0x9000_0000, 0x9000_1000, true, 0, ""),
            part(0xa000_0000, 0xa000_1000, true, 0, "[vdso]"),
            part(0xb000_0000, 0xb000_1000, true, 0x9000, "/memfd:doublemapper (deleted)"),
            // An assembly with code compiled ahead of time: its sections lie apart, and it is mapped once more as data.
            part(0xc000_0000, 0xc000_1000, false, 0, "/a.dll"),
            part(0xc000_1000, 0xc000_2000, false, 0, ""),
            part(0xc001_0000, 0xc001_2000, true, 0, "/a.dll"),
            part(0xd000_0000, 0xd000_2000, false, 0, "/a.dll"),
        ];
        let start_of = |path: &str| match path {
            "/fixed" => elf(&[(0, 0x40_0000), (0x1000, 0x40_1000)]),
            "/moved" => elf(&[(0, 0), (0x1010, 0x2010)]),
            _ => Vec::new(),
        };
        let module = |path: &str, base, size| Module { path: path.into(), base, size };
        assert_eq!(
            modules_with(&mappings, start_of),
            [
                module("/fixed", 0, 0x40_3000),
                module("/moved", 0x7000_0000, 0x3000),
                module("[vdso]", 0xa000_0000, 0x1000),
                module("/a.dll", 0xc000_0000, 0x12000)
            ]
        );
    }

    #[test]
    fn damaged_headers_give_no_address() {
        assert_eq!(address_of(&elf(&[(0x1010, 0x2010)]), 0x1000), Some(0x2000));
        assert_eq!(address_of(&elf(&[(0x1010, 0x2010)]), 0), None);
        assert_eq!(address_of(&elf(&[(0, 0)])[..70], 0), None);
        assert_eq!(address_of(b"\x7fELF\x02\x01", 0), None);
    }

    #[test]
    fn our_own_file_is_there() {
        let own = std::env::current_exe().unwrap();
        let modules = modules(&mappings(std::process::id() as pid_t));
        let here = our_own_file_is_there as fn() as usize as u64;
        let module = modules.iter().find(|module| module.path == own).unwrap();
        assert!(here.checked_sub(module.base).is_some_and(|offset| offset < module.size));
    }
}
