//! Where the samples of a .NET program are. Its runtime writes with EventPipe (NetTrace, version 4) the code that the
//! JIT made of each method and which offsets in it came from which in the IL.
//!
//! WHY: the runtime can sample too, but stops a thread only where the collector could, so a loop that calls something
//! is counted as what runs after it. The samples are those of `asmway-watch`, which stops a thread anywhere.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use crate::model::{Arch, Bytecode, Image};
use crate::run::alloc::Allocation;
use crate::run::calls::Paths;
use crate::run::profile::Samples;
use crate::run::unwind::{At, Path};

/// What stands for all code that is not of the build.
const OUTSIDE: &str = ".NET";

const RUNTIME: &str = "Microsoft-Windows-DotNETRuntime";
const RUNDOWN: &str = "Microsoft-Windows-DotNETRuntimeRundown";
#[derive(Clone, Copy)]
struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, at: 0 }
    }

    fn done(&self) -> bool {
        self.at >= self.bytes.len()
    }

    fn bytes(&mut self, count: usize) -> Option<&'a [u8]> {
        let taken = self.bytes.get(self.at..self.at.checked_add(count)?)?;
        self.at += count;
        Some(taken)
    }

    fn array<const N: usize>(&mut self) -> Option<[u8; N]> {
        self.bytes(N)?.try_into().ok()
    }

    fn u8(&mut self) -> Option<u8> {
        self.array().map(u8::from_le_bytes)
    }

    fn u16(&mut self) -> Option<u16> {
        self.array().map(u16::from_le_bytes)
    }

    fn u32(&mut self) -> Option<u32> {
        self.array().map(u32::from_le_bytes)
    }

    fn u64(&mut self) -> Option<u64> {
        self.array().map(u64::from_le_bytes)
    }

    fn var(&mut self) -> Option<u64> {
        let mut value = 0;
        for shift in (0..64).step_by(7) {
            let byte = self.u8()?;
            value |= u64::from(byte & 0x7f) << shift;
            if byte < 0x80 {
                return Some(value);
            }
        }
        None
    }

    /// UTF-16 up to a zero.
    fn text(&mut self) -> Option<String> {
        let mut units = Vec::new();
        loop {
            match self.u16()? {
                0 => return Some(String::from_utf16_lossy(&units)),
                unit => units.push(unit),
            }
        }
    }
}

/// The collector says of about each 100 KB what was allocated.
const TICK: u32 = 10;

/// The code that the JIT made of one method, once.
struct Jitted {
    start: u64,
    size: u64,
    module: u64,
    token: u32,
    name: String,
    /// Offsets in the code with the offsets in the IL that they came from, by the former.
    il: Vec<(u32, u32)>,
}

#[derive(Default)]
struct Trace {
    pointer: usize,
    /// Provider and event of each kind of event, by the number that the file gives it.
    kinds: HashMap<u32, (String, u32)>,
    methods: Vec<Jitted>,
    stacks: HashMap<u32, Vec<u64>>,
    /// The type, the bytes and the stack of each sampled allocation.
    allocated: Vec<(String, u64, Vec<u64>)>,
    /// Where each of them starts.
    starts: BTreeSet<u64>,
    /// The last method of each id, which the map of offsets that follows is of.
    last: HashMap<u64, usize>,
    /// The file name of each module.
    modules: HashMap<u64, String>,
}

impl Trace {
    fn metadata(&mut self, payload: &[u8]) -> Option<()> {
        let mut reader = Reader::new(payload);
        let id = reader.u32()?;
        let provider = reader.text()?;
        let event = reader.u32()?;
        self.kinds.insert(id, (provider, event));
        Some(())
    }

    fn event(&mut self, kind: u32, stack: u32, payload: &[u8]) -> Option<()> {
        let Some((provider, event)) = self.kinds.get(&kind) else { return Some(()) };
        let mut reader = Reader::new(payload);
        match (provider.as_str(), *event) {
            (RUNTIME, TICK) => {
                reader.bytes(4 + 4 + 2)?;
                let bytes = reader.u64()?;
                reader.bytes(self.pointer)?;
                let kind = reader.text()?;
                let stack = self.stacks.get(&stack).cloned().unwrap_or_default();
                self.allocated.push((kind, bytes, stack));
            }
            // A method that was loaded, and one that was still there at the end.
            (RUNTIME, 143) | (RUNDOWN, 144) => {
                let (id, module, start) = (reader.u64()?, reader.u64()?, reader.u64()?);
                let size = u64::from(reader.u32()?);
                let token = reader.u32()?;
                reader.u32()?;
                let (namespace, name) = (reader.text()?, reader.text()?);
                // At the end, those that are still there are listed again.
                if self.starts.insert(start) {
                    self.last.insert(id, self.methods.len());
                    let name = format!("{namespace}.{name}");
                    self.methods.push(Jitted { start, size, module, token, name, il: Vec::new() });
                }
            }
            // Only while the program runs is this written after the method that it is of.
            (RUNTIME, 190) => {
                let id = reader.u64()?;
                reader.u64()?;
                reader.u8()?;
                let count = usize::from(reader.u16()?);
                let mut il = Reader::new(reader.bytes(4 * count)?);
                let mut native = Reader::new(reader.bytes(4 * count)?);
                let mut map = Vec::with_capacity(count);
                for _ in 0..count {
                    let (from, to) = (il.u32()?, native.u32()?);
                    // Above are the marks of code that is of no instruction: the start and end of the method.
                    if from < 0xffff_fff0 {
                        map.push((to, from));
                    }
                }
                map.sort_unstable();
                if let Some(method) = self.last.get(&id).and_then(|&at| self.methods.get_mut(at)) {
                    method.il = map;
                }
            }
            (RUNTIME, 152) | (RUNDOWN, 153 | 154) => {
                let module = reader.u64()?;
                reader.u64()?;
                reader.u64()?;
                let path = reader.text()?;
                let name = path.rsplit(['/', '\\']).next().unwrap_or_default();
                self.modules.insert(module, name.to_owned());
            }
            _ => {}
        }
        Some(())
    }

    /// The events of a block of events or of metadata.
    fn events(&mut self, block: &[u8], metadata: bool) -> Option<()> {
        let mut reader = Reader::new(block);
        let header = usize::from(reader.u16()?);
        let flags = reader.u16()?;
        // Only the short headers are written.
        if flags & 1 == 0 {
            return None;
        }
        reader.at = header;
        let (mut kind, mut stack, mut size) = (0, 0, 0);
        while !reader.done() {
            let flags = reader.u8()?;
            if flags & 1 != 0 {
                kind = u32::try_from(reader.var()?).ok()?;
            }
            if flags & 2 != 0 {
                reader.var()?;
                reader.var()?;
                reader.var()?;
            }
            if flags & 4 != 0 {
                reader.var()?;
            }
            if flags & 8 != 0 {
                stack = u32::try_from(reader.var()?).ok()?;
            }
            reader.var()?;
            for activity in [16, 32] {
                if flags & activity != 0 {
                    reader.bytes(16)?;
                }
            }
            if flags & 128 != 0 {
                size = usize::try_from(reader.var()?).ok()?;
            }
            let payload = reader.bytes(size)?;
            if metadata {
                self.metadata(payload)?;
            } else {
                self.event(kind, stack, payload)?;
            }
        }
        Some(())
    }

    fn stack_block(&mut self, block: &[u8]) -> Option<()> {
        let mut reader = Reader::new(block);
        let first = reader.u32()?;
        for at in 0..reader.u32()? {
            let size = usize::try_from(reader.u32()?).ok()?;
            let mut addresses = Reader::new(reader.bytes(size)?);
            let mut stack = Vec::new();
            while !addresses.done() {
                stack.push(if self.pointer == 4 { u64::from(addresses.u32()?) } else { addresses.u64()? });
            }
            self.stacks.insert(first.checked_add(at)?, stack);
        }
        Some(())
    }

    /// As much of the file as can be read: a runtime that was ended leaves it unfinished.
    fn read(file: &[u8]) -> Option<Self> {
        let mut reader = Reader::new(file);
        if reader.bytes(8)? != b"Nettrace" {
            return None;
        }
        let length = usize::try_from(reader.u32()?).ok()?;
        reader.bytes(length)?;
        let mut trace = Self::default();
        while trace.object(&mut reader).is_some() {}
        (trace.pointer > 0).then_some(trace)
    }

    fn object(&mut self, reader: &mut Reader<'_>) -> Option<()> {
        // The start of an object and of its type, whose own type is none.
        if reader.bytes(3)? != [5, 5, 1] {
            return None;
        }
        reader.u32()?;
        reader.u32()?;
        let length = usize::try_from(reader.u32()?).ok()?;
        let name = reader.bytes(length)?;
        reader.u8()?;
        if name == b"Trace" {
            reader.bytes(16 + 8 + 8)?;
            self.pointer = usize::try_from(reader.u32()?).ok()?;
            reader.bytes(12)?;
        } else {
            let size = usize::try_from(reader.u32()?).ok()?;
            // Blocks start at a multiple of 4.
            reader.at = reader.at.next_multiple_of(4);
            let block = reader.bytes(size)?;
            match name {
                b"MetadataBlock" => self.events(block, true)?,
                b"EventBlock" => self.events(block, false)?,
                b"StackBlock" => self.stack_block(block)?,
                // A point after which the numbers of the stacks start again.
                b"SPBlock" => self.stacks.clear(),
                _ => {}
            }
        }
        reader.u8()?;
        Some(())
    }
}

/// The place of a name in the list, which it is added to when new.
fn number(names: &mut Vec<String>, name: &str) -> usize {
    names.iter().position(|known| known == name).unwrap_or_else(|| {
        names.push(name.to_owned());
        names.len() - 1
    })
}

/// The method whose code is at the address. `methods` is sorted by their starts.
fn jitted(methods: &[Jitted], address: u64) -> Option<&Jitted> {
    let found = methods.partition_point(|method| method.start <= address);
    let found = found.checked_sub(1).and_then(|at| methods.get(at));
    found.filter(|method| address - method.start < method.size)
}

/// The instruction of the build that the code at the address came from.
fn in_build(
    method: &Jitted,
    address: u64,
    modules: &HashMap<u64, String>,
    bytecode: &Bytecode,
    file: &str,
) -> Option<u64> {
    let _ = modules.get(&method.module).filter(|name| name.eq_ignore_ascii_case(file))?;
    let start = bytecode.tokens.get(&(method.token & 0x00ff_ffff))?;
    let offset = u32::try_from(address - method.start).unwrap_or(u32::MAX);
    let at = method.il.partition_point(|&(native, _)| native <= offset);
    let il = at.checked_sub(1).and_then(|at| method.il.get(at)).map_or(0, |&(_, il)| il);
    Some(start + u64::from(il))
}

/// The sampled allocations of a run. `None`: `trace` is no such file.
#[must_use]
pub fn allocations(trace: &[u8], image: &Image, file: &str) -> Option<Vec<Allocation>> {
    let bytecode = image.bytecode.as_ref().filter(|_| image.arch == Arch::Cil)?;
    let mut trace = Trace::read(trace)?;
    trace.methods.sort_by_key(|method| method.start);
    let allocation = |(kind, bytes, stack): (String, u64, Vec<u64>)| {
        // Each is a place that its caller continues at, after the call.
        let at = stack.iter().find_map(|address| {
            let address = address.saturating_sub(1);
            in_build(jitted(&trace.methods, address)?, address, &trace.modules, bytecode, file)
        });
        Allocation { at, kind, bytes }
    };
    Some(std::mem::take(&mut trace.allocated).into_iter().map(allocation).collect())
}

/// Code that was loaded into the process.
pub struct Loaded<'a> {
    pub base: u64,
    pub size: u64,
    pub name: &'a str,
}

/// A thread at the moment it was stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Stop {
    /// The absolute address that it was at.
    pub address: u64,
    /// Where the code of the modules that it was in goes back to, when that is in none of them.
    pub caller: Option<u64>,
}

/// The samples of a run for the build `image` whose file is named `file`, by address and as paths of calls. `modules`
/// is what was loaded beside the code of the JIT. `None`: `trace` is no such file.
#[must_use]
pub fn read(
    trace: &[u8],
    image: &Image,
    file: &str,
    stops: &[Stop],
    modules: &[Loaded<'_>],
) -> Option<(Samples, Paths)> {
    let bytecode = image.bytecode.as_ref().filter(|_| image.arch == Arch::Cil)?;
    let mut trace = Trace::read(trace)?;
    trace.methods.sort_by_key(|method| method.start);
    // The build first, then every module outside of it.
    let mut names = vec!["build".to_owned()];
    let mut others: BTreeMap<&str, u64> = BTreeMap::new();
    let mut place = |address: u64, names: &mut Vec<String>| {
        let method = jitted(&trace.methods, address)?;
        Some(match in_build(method, address, &trace.modules, bytecode, file) {
            Some(offset) => At { module: 0, offset },
            None => {
                let next = others.len() as u64;
                let offset = *others.entry(&method.name).or_insert(next);
                At { module: number(names, OUTSIDE), offset }
            }
        })
    };
    let mut counts: BTreeMap<Stop, u64> = BTreeMap::new();
    for &stop in stops {
        *counts.entry(stop).or_default() += 1;
    }
    let mut samples = Samples::default();
    let mut found: Vec<(Vec<At>, u64)> = Vec::new();
    for (stop, count) in counts {
        let places = match place(stop.address, &mut names) {
            Some(at) => vec![at],
            None => {
                let module = modules.iter().find(|m| stop.address.checked_sub(m.base).is_some_and(|at| at < m.size));
                let leaf = match module {
                    Some(module) => At { module: number(&mut names, module.name), offset: stop.address - module.base },
                    None => At { module: number(&mut names, "no module"), offset: 0 },
                };
                // What a caller continues at is after its call.
                let caller = stop.caller.and_then(|at| place(at.saturating_sub(1), &mut names));
                std::iter::once(leaf).chain(caller).collect()
            }
        };
        match places.first() {
            Some(&At { module: 0, offset }) => *samples.at.entry(offset).or_default() += count,
            Some(at) => *samples.elsewhere.entry(names.get(at.module)?.clone()).or_default() += count,
            None => {}
        }
        found.push((places, count));
    }
    let mut paths = Paths::default();
    for (places, count) in found {
        let mut one = Paths::default();
        one.add(&Path { places, whole: true, beyond: None }, Some(0), 0, &names);
        paths.merge_times(&one, count);
    }
    for (name, offset) in &others {
        paths.name_place(OUTSIDE, *offset, name);
    }
    Some((samples, paths))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wide(text: &str) -> Vec<u8> {
        text.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect()
    }

    /// One object of the file, whose block starts at a multiple of 4.
    fn object(out: &mut Vec<u8>, name: &str, content: &[u8]) {
        out.extend([5, 5, 1, 4, 0, 0, 0, 4, 0, 0, 0]);
        out.extend((name.len() as u32).to_le_bytes());
        out.extend(name.as_bytes());
        out.push(6);
        if name != "Trace" {
            out.extend((content.len() as u32).to_le_bytes());
            out.resize(out.len().next_multiple_of(4), 0);
        }
        out.extend(content);
        out.push(6);
    }

    /// Events with short headers, each with its kind and its size, and no stack.
    fn block(events: &[(u8, Vec<u8>)]) -> Vec<u8> {
        let mut out = vec![20, 0, 1, 0];
        out.resize(20, 0);
        for (kind, payload) in events {
            out.extend([1 | 128, *kind, 0, payload.len() as u8]);
            out.extend(payload);
        }
        out
    }

    fn kind(number: u32, event: u32) -> (u8, Vec<u8>) {
        let mut payload = number.to_le_bytes().to_vec();
        payload.extend(wide(RUNTIME));
        payload.extend(event.to_le_bytes());
        (0, payload)
    }

    /// A method `A.F` of token 2 of the module 7 at 0x5000, whose native offset 8 is from IL offset 4.
    fn trace() -> Vec<u8> {
        let mut file = b"Nettrace\x14\0\0\0!FastSerialization.1".to_vec();
        let mut head = vec![0; 32];
        head.extend(8u32.to_le_bytes());
        head.extend([0; 12]);
        object(&mut file, "Trace", &head);
        object(&mut file, "MetadataBlock", &block(&[kind(1, 143), kind(2, 190), kind(3, 152)]));
        let mut load = Vec::new();
        for value in [1u64, 7, 0x5000] {
            load.extend(value.to_le_bytes());
        }
        for value in [0x100u32, 0x0600_0002, 0] {
            load.extend(value.to_le_bytes());
        }
        load.extend(wide("A"));
        load.extend(wide("F"));
        let mut map = Vec::new();
        for value in [1u64, 0] {
            map.extend(value.to_le_bytes());
        }
        map.extend([0, 2, 0]);
        // The IL offsets, then the native ones.
        for value in [0u32, 4, 0, 8] {
            map.extend(value.to_le_bytes());
        }
        let mut module = Vec::new();
        for value in [7u64, 1, 0] {
            module.extend(value.to_le_bytes());
        }
        module.extend(wide("C:\\x\\A.dll"));
        object(&mut file, "EventBlock", &block(&[(1, load), (2, map), (3, module)]));
        file.push(1);
        file
    }

    #[test]
    fn samples_in_the_code_of_the_build_and_called_from_it() {
        let tokens = [(2, 0x1000)].into();
        let bytecode = Bytecode { tokens, ..Bytecode::default() };
        let image = Image { arch: Arch::Cil, bytecode: Some(bytecode), ..Image::default() };
        let modules = [Loaded { base: 0x9000, size: 0x100, name: "crt.dll" }];
        let stops = [
            Stop { address: 0x5009, caller: None },
            Stop { address: 0x9004, caller: Some(0x5005) },
            Stop { address: 0x2, caller: None },
        ];
        let (samples, paths) = read(&trace(), &image, "a.dll", &stops, &modules).unwrap();
        assert_eq!(allocations(&trace(), &image, "a.dll"), Some(Vec::new()));
        assert_eq!(samples.at, [(0x1004, 1)].into());
        assert_eq!(samples.elsewhere, [("crt.dll".to_owned(), 1), ("no module".to_owned(), 1)].into());
        assert_eq!(paths.stopped_in(), ["crt.dll".to_owned(), "no module".to_owned()].into());
        assert!(read(b"Nettrace", &image, "a.dll", &stops, &modules).is_none());
    }
}
