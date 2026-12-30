//! Where the samples of a .NET program are. Its runtime writes with EventPipe (NetTrace, version 4) the code that the
//! JIT made of each method and which offsets in it came from which in the IL.
//!
//! WHY: the runtime can sample too, but stops a thread only where the collector could, so a loop that calls something
//! is counted as what runs after it. The samples are those of `asmway-watch`, which stops a thread anywhere.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use crate::model::{Arch, Bytecode, Image, Precompiled};
use crate::run::alloc::Allocation;
use crate::run::calls::Paths;
use crate::run::profile::Samples;
use crate::run::unwind::{At, Path, Table, Thread, Unwinder};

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

/// The methods that the JIT inlined, by the name of the method of the build that has them.
pub type Inlined = BTreeMap<String, BTreeSet<String>>;

/// The JIT put the code of one method into another.
const INLINED: u32 = 185;

/// Tiers of code, in bits 7 to 9 of the flags of a method: compiled fast for the first calls, and compiled while such
/// code ran, to go on in the middle of its loop.
const QUICK: u32 = 3;
const ON_STACK: u32 = 5;

/// The collector says of about each 100 KB what was allocated.
const TICK: u32 = 10;

/// The code that the JIT made of one method, once.
struct Jitted {
    /// What the runtime calls the method in every version of its code.
    id: u64,
    /// How it was compiled, as `QUICK` or `ON_STACK`.
    tier: u32,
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
    /// The maps of the list at the end, by the id of the method that is listed after each.
    listed: HashMap<u64, Vec<(u32, u32)>>,
    /// The file name of each module.
    modules: HashMap<u64, String>,
    /// By the name of the method whose code it went into.
    inlined: Inlined,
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
            (RUNTIME, INLINED) => {
                // The method that was compiled, the one that called, and the one that was inlined, each as namespace,
                // name and signature.
                let mut texts = Vec::with_capacity(8);
                for _ in 0..8 {
                    texts.push(reader.text()?);
                }
                if let [namespace, name, _, _, _, _, into_namespace, into_name] = texts.as_slice() {
                    let method = format!("{namespace}.{name}");
                    self.inlined.entry(method).or_default().insert(format!("{into_namespace}.{into_name}"));
                }
            }
            // A method that was loaded, and one that was still there at the end.
            (RUNTIME, 143) | (RUNDOWN, 144) => {
                let (id, module, start) = (reader.u64()?, reader.u64()?, reader.u64()?);
                let size = u64::from(reader.u32()?);
                let token = reader.u32()?;
                let tier = (reader.u32()? >> 7) & 7;
                let (namespace, name) = (reader.text()?, reader.text()?);
                let map = if *event == 144 { self.listed.remove(&id) } else { None };
                // At the end, those that are still there are listed again.
                if self.starts.insert(start) {
                    self.last.insert(id, self.methods.len());
                    let name = format!("{namespace}.{name}");
                    let il = map.unwrap_or_default();
                    self.methods.push(Jitted { id, tier, start, size, module, token, name, il });
                } else if let Some(map) = map
                    && let Some(method) = self.methods.iter_mut().rfind(|method| method.start == start)
                {
                    method.il = map;
                }
            }
            // While the program runs this follows the method that it is of, in the list at the end it comes before it.
            (RUNTIME, 190) | (RUNDOWN, 150) => {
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
                if *event == 150 {
                    self.listed.insert(id, map);
                } else if let Some(method) = self.last.get(&id).and_then(|&at| self.methods.get_mut(at)) {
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

    /// Gives the methods whose code was compiled ahead of time the offsets that the file has of them: the runtime says
    /// those of the code that it made itself only.
    fn precompiled(&mut self, bytecode: &Bytecode, file: &str) {
        let Precompiled { entries, maps } = &bytecode.precompiled;
        let of_build = |method: &Jitted| {
            method.il.is_empty() && self.modules.get(&method.module).is_some_and(|name| name.eq_ignore_ascii_case(file))
        };
        // Where the file is loaded, which what is loaded as a whole says of each method that the file has by number.
        let mut bases: BTreeMap<u64, usize> = BTreeMap::new();
        for method in self.methods.iter().filter(|method| of_build(method)) {
            let entry = entries.get(&(method.token & 0x00ff_ffff));
            let base = entry.and_then(|&entry| method.start.checked_sub(u64::from(entry)));
            // A file is loaded at the start of a page.
            if let Some(base) = base.filter(|base| base.is_multiple_of(0x1000)) {
                *bases.entry(base).or_default() += 1;
            }
        }
        let Some((&base, _)) = bases.iter().max_by_key(|&(_, &count)| count) else { return };
        let found: Vec<(usize, Vec<(u32, u32)>)> = (self.methods.iter().enumerate())
            .filter(|(_, method)| of_build(method))
            .filter_map(|(at, method)| {
                let start = u32::try_from(method.start.checked_sub(base)?).ok()?;
                Some((at, maps.get(&start)?.clone()))
            })
            .collect();
        for (at, map) in found {
            if let Some(method) = self.methods.get_mut(at) {
                method.il = map;
            }
        }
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
    trace.precompiled(bytecode, file);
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

/// A thread at the moment it was stopped, with its stack.
#[derive(Debug, Clone)]
pub struct Stop {
    /// The absolute address that it was at.
    pub address: u64,
    pub registers: [u64; 16],
    pub stack: Vec<u8>,
}

/// The samples of a run for the build `image` whose file is named `file`, by address and as paths of calls.
///
/// `modules` are the file names of those that `unwinder` was given, by their numbers, with where each is loaded;
/// `code` reads the memory of the program as it was copied while it ran. `None`: `trace` is no such file.
#[must_use]
pub fn read(
    trace: &[u8],
    image: &Image,
    file: &str,
    stops: &[Stop],
    mut unwinder: Unwinder,
    modules: &[(u64, String)],
    code: impl Fn(u64, usize) -> Option<Vec<u8>>,
) -> Option<(Samples, Paths, Inlined)> {
    let bytecode = image.bytecode.as_ref().filter(|_| image.arch == Arch::Cil)?;
    let mut trace = Trace::read(trace)?;
    trace.methods.sort_by_key(|method| method.start);
    trace.precompiled(bytecode, file);
    // Each method is a module of its own, after those of the files.
    for (at, method) in trace.methods.iter().enumerate() {
        let bytes = |method: &Jitted| usize::try_from(method.size).ok().and_then(|size| code(method.start, size));
        let replaced = (method.tier == ON_STACK)
            .then(|| trace.methods.iter().find(|other| other.id == method.id && other.tier == QUICK))
            .flatten()
            .and_then(bytes);
        let table = bytes(method).map(|code| match replaced {
            Some(replaced) => Table::replacing(&code, &replaced),
            None => Table::of_prologue(&code),
        });
        unwinder.add_method(modules.len() + at, method.start, method.size, table);
    }
    // The build first, then every module outside of it.
    let mut names = vec!["build".to_owned()];
    let mut others: BTreeMap<&str, u64> = BTreeMap::new();
    let mut samples = Samples::default();
    // How many stops were in each method of the build itself.
    let mut busy: BTreeMap<&str, usize> = BTreeMap::new();
    let mut found: BTreeMap<Vec<(usize, u64)>, (bool, u64)> = BTreeMap::new();
    for stop in stops {
        let thread = Thread { address: stop.address, registers: stop.registers, stack: &stop.stack };
        let path = unwinder.path(&thread);
        let mut places = Vec::new();
        for At { module, offset } in path.places {
            let at = if let Some((_, name)) = modules.get(module) {
                (number(&mut names, name), offset)
            } else {
                let Some(method) = trace.methods.get(module - modules.len()) else { continue };
                let address = method.start + offset;
                match in_build(method, address, &trace.modules, bytecode, file) {
                    Some(offset) => {
                        if places.is_empty() {
                            *busy.entry(&method.name).or_default() += 1;
                        }
                        (0, offset)
                    }
                    None => {
                        let next = others.len() as u64;
                        (number(&mut names, OUTSIDE), *others.entry(&method.name).or_insert(next))
                    }
                }
            };
            places.push(at);
        }
        if places.is_empty() {
            places.push((number(&mut names, "no module"), 0));
        }
        let one = found.entry(places).or_insert((path.whole, 0));
        one.1 += 1;
    }
    let mut paths = Paths::default();
    for (places, (whole, count)) in found {
        match places.first() {
            Some(&(0, offset)) => *samples.at.entry(offset).or_default() += count,
            Some(&(module, _)) => *samples.elsewhere.entry(names.get(module)?.clone()).or_default() += count,
            None => {}
        }
        let places = places.into_iter().map(|(module, offset)| At { module, offset }).collect();
        let mut one = Paths::default();
        one.add(&Path { places, whole, beyond: None }, Some(0), 0, &names);
        paths.merge_times(&one, count);
    }
    for (name, offset) in &others {
        paths.name_place(OUTSIDE, *offset, name);
    }
    // Only where it matters: in a method that has at least a hundredth of the stops.
    let mut inlined = std::mem::take(&mut trace.inlined);
    inlined.retain(|method, _| busy.get(method.as_str()).is_some_and(|&count| count * 100 >= stops.len()));
    Some((samples, paths, inlined))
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
        object(&mut file, "MetadataBlock", &block(&[kind(1, 143), kind(2, 190), kind(3, 152), kind(4, 185)]));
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
        // The one compiled, the one that called, and the one that went in, with their signatures.
        let inlined = ["A", "F", "", "A", "F", "", "B", "G"].into_iter().flat_map(wide).collect();
        object(&mut file, "EventBlock", &block(&[(1, load), (2, map), (3, module), (4, inlined)]));
        file.push(1);
        file
    }

    #[test]
    fn samples_in_the_code_of_the_build_and_called_from_it() {
        let tokens = [(2, 0x1000)].into();
        let bytecode = Bytecode { tokens, ..Bytecode::default() };
        let image = Image { arch: Arch::Cil, bytecode: Some(bytecode), ..Image::default() };
        let mut unwinder = Unwinder::default();
        unwinder.add(0, 0x9000, 0x100, None);
        let modules = [(0x9000, "crt.dll".to_owned())];
        let stop = |address| Stop { address, registers: [0; 16], stack: Vec::new() };
        let stops = [stop(0x5009), stop(0x9004), stop(0x2)];
        // All `ret`: a method that takes no stack.
        let code = |_, size| Some(vec![0xc3; size]);
        let (samples, paths, inlined) = read(&trace(), &image, "a.dll", &stops, unwinder, &modules, code).unwrap();
        assert_eq!(inlined, [("A.F".to_owned(), ["B.G".to_owned()].into())].into());
        assert_eq!(samples.at, [(0x1004, 1)].into());
        assert_eq!(samples.elsewhere, [("crt.dll".to_owned(), 1), ("no module".to_owned(), 1)].into());
        assert_eq!(paths.stopped_in(), ["crt.dll".to_owned(), "no module".to_owned()].into());
        assert_eq!(allocations(&trace(), &image, "a.dll"), Some(Vec::new()));
        assert!(read(b"Nettrace", &image, "a.dll", &stops, Unwinder::default(), &[], code).is_none());
    }

    #[test]
    fn the_list_at_the_end_gives_a_map_before_its_method() {
        let mut trace = Trace::default();
        trace.kinds.insert(1, (RUNDOWN.to_owned(), 150));
        trace.kinds.insert(2, (RUNDOWN.to_owned(), 144));
        let mut map = [1u64, 0].map(u64::to_le_bytes).concat();
        map.extend([0, 1, 0]);
        map.extend([4u32, 8].map(u32::to_le_bytes).concat());
        let mut load = [1u64, 7, 0x5000].map(u64::to_le_bytes).concat();
        load.extend([0x100u32, 0x0600_0002, 0].map(u32::to_le_bytes).concat());
        load.extend(wide("A"));
        load.extend(wide("F"));
        assert!(trace.event(1, 0, &map).is_some() && trace.event(2, 0, &load).is_some());
        assert_eq!(trace.methods.iter().map(|method| method.il.clone()).collect::<Vec<_>>(), [[(8, 4)]]);
    }

    #[test]
    fn code_compiled_ahead_of_time_takes_its_offsets_from_the_file() {
        let mut trace = Trace::default();
        trace.modules.insert(7, "A.dll".to_owned());
        let method = |start, token| Jitted {
            id: 0,
            tier: 0,
            start,
            size: 0x10,
            module: 7,
            token,
            name: String::new(),
            il: Vec::new(),
        };
        // The file is at 0x40000. It has the first by its number, and the second, of a type with a type argument, only
        // by where it starts.
        trace.methods = vec![method(0x41000, 0x0600_0001), method(0x41020, 0x0600_0002)];
        let precompiled = Precompiled {
            entries: [(1, 0x1000)].into(),
            maps: [(0x1000, vec![(0, 0)]), (0x1020, vec![(4, 2)])].into(),
        };
        trace.precompiled(&Bytecode { precompiled, ..Bytecode::default() }, "a.dll");
        assert_eq!(trace.methods.iter().map(|method| method.il.clone()).collect::<Vec<_>>(), [[(0, 0)], [(4, 2)]]);
    }
}
