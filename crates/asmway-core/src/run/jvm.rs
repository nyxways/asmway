//! Where the samples of a JVM are, from the file that the agent of `asmway-watch` writes: the code that the JIT made
//! of each method, the methods inlined at each place in it, and sampled allocations.

use std::collections::{BTreeMap, HashMap};

use crate::load::class::method_name;
use crate::model::{Arch, Function, Image};
use crate::run::alloc::Allocation;
use crate::run::calls::Paths;
use crate::run::eventpipe::Stop;
use crate::run::profile::Samples;
use crate::run::unwind::{At, Path, Table, Thread, Unwinder};

/// What stands for all code that is not of the build.
const OUTSIDE: &str = "java";
/// The name of the block of the interpreter.
const INTERPRETER: &str = "Interpreter";

/// A method and an offset in its bytecode.
type Frame = (u64, u64);

/// Code that the JVM made: of a compiled method, or another part of it.
#[derive(Default)]
struct Block<'a> {
    start: u64,
    size: u64,
    /// Where it is not a compiled method.
    name: Option<&'a str>,
    /// The frames, the inlined one first, of the code before each offset.
    places: Vec<(u64, Vec<Frame>)>,
}

#[derive(Default)]
struct Report<'a> {
    blocks: Vec<Block<'a>>,
    /// Class, name and descriptor.
    methods: HashMap<u64, (&'a str, &'a str, &'a str)>,
    /// Size and number of each method by where its bytecode is.
    bytecode: BTreeMap<u64, (u64, u64)>,
    allocations: Vec<(u64, &'a str, Vec<Frame>)>,
    /// Of a JVM before Java 9, whose interpreter has one word less in its frames.
    old: bool,
}

fn frames<'a>(parts: impl Iterator<Item = &'a str>) -> Vec<Frame> {
    let frame = |part: &str| {
        let (method, offset) = part.split_once(':')?;
        Some((method.parse().ok()?, offset.parse().unwrap_or(0)))
    };
    parts.filter_map(frame).collect()
}

impl<'a> Report<'a> {
    /// A line that was not written to its end is left out.
    fn read(text: &'a str) -> Self {
        let mut report = Self::default();
        let mut compiled = None;
        for line in text.split_inclusive('\n').filter_map(|line| line.strip_suffix('\n')) {
            let mut parts = line.split('\t');
            let kind = parts.next();
            let mut number = || parts.next().and_then(|part| part.parse().ok());
            match kind {
                Some("C") => {
                    let (Some(start), Some(size)) = (number(), number()) else { continue };
                    compiled = Some(report.blocks.len());
                    report.blocks.push(Block { start, size, ..Block::default() });
                }
                Some("P") => {
                    let Some(offset) = number() else { continue };
                    if let Some(block) = compiled.and_then(|at| report.blocks.get_mut(at)) {
                        block.places.push((offset, frames(parts)));
                    }
                }
                Some("D") => {
                    let (Some(start), Some(size)) = (number(), number()) else { continue };
                    let name = parts.next();
                    report.blocks.push(Block { start, size, name, places: Vec::new() });
                }
                Some("M") => {
                    let Some(method) = number() else { continue };
                    if let (Some(class), Some(name), Some(descriptor)) = (parts.next(), parts.next(), parts.next()) {
                        report.methods.insert(method, (class, name, descriptor));
                    }
                }
                Some("I") => {
                    let (Some(at), Some(size), Some(method)) = (number(), number(), number()) else { continue };
                    report.bytecode.insert(at, (size, method));
                }
                Some("V") => report.old = number().is_some_and(|major| major < 9),
                Some("A") => {
                    let Some(bytes) = number() else { continue };
                    let Some(class) = parts.next() else { continue };
                    report.allocations.push((bytes, class, frames(parts)));
                }
                _ => {}
            }
        }
        for block in &mut report.blocks {
            block.places.sort_by_key(|&(offset, _)| offset);
        }
        report
    }

    /// The method whose bytecode is at `address`, and the offset in it.
    fn interpreted(&self, address: u64) -> Option<(u64, u64)> {
        let (&at, &(size, method)) = self.bytecode.range(..=address).next_back()?;
        (address - at < size).then_some((method, address - at))
    }

    fn name(&self, method: u64) -> Option<String> {
        let (class, name, descriptor) = self.methods.get(&method)?;
        let class = class.strip_prefix('L').and_then(|class| class.strip_suffix(';')).unwrap_or(class);
        method_name(&class.replace('/', "."), name, descriptor)
    }
}

/// The name of a class as its signature, such as `[I` or `Ljava/lang/Integer;`, says it.
fn class_name(signature: &str) -> String {
    let element = signature.trim_start_matches('[');
    let name = match element {
        "Z" => "boolean",
        "B" => "byte",
        "C" => "char",
        "S" => "short",
        "I" => "int",
        "J" => "long",
        "F" => "float",
        "D" => "double",
        _ => element.strip_prefix('L').and_then(|name| name.strip_suffix(';')).unwrap_or(element),
    };
    name.replace('/', ".") + &"[]".repeat(signature.len() - element.len())
}

/// The methods of the build by their names.
fn own(image: &Image) -> HashMap<&str, &Function> {
    image.functions.iter().filter_map(|function| Some((function.name.as_deref()?, function))).collect()
}

fn address(function: &Function, offset: u64) -> u64 {
    function.address + offset.min(function.size.saturating_sub(1))
}

/// The sampled allocations of a run. `None`: the build is not of a JVM.
#[must_use]
pub fn allocations(text: &str, image: &Image) -> Option<Vec<Allocation>> {
    if image.arch != Arch::Jvm {
        return None;
    }
    let report = Report::read(text);
    let own = own(image);
    let allocation = |(bytes, class, calls): &(u64, &str, Vec<Frame>)| {
        let at =
            calls.iter().find_map(|&(method, offset)| Some(address(own.get(report.name(method)?.as_str())?, offset)));
        Allocation { at, kind: class_name(class), bytes: *bytes }
    };
    Some(report.allocations.iter().map(allocation).collect())
}

/// The samples of a run for the build `image`, by address and as paths of calls. The other arguments are as those of
/// `eventpipe::read`.
#[must_use]
pub fn read(
    text: &str,
    image: &Image,
    stops: &[Stop],
    mut unwinder: Unwinder,
    modules: &[(u64, String)],
    code: impl Fn(u64, usize) -> Option<Vec<u8>>,
) -> Option<(Samples, Paths)> {
    if image.arch != Arch::Jvm {
        return None;
    }
    let report = Report::read(text);
    if report.blocks.is_empty() {
        return None;
    }
    // Each block is a module of its own, after those of the files.
    for (at, block) in report.blocks.iter().enumerate() {
        let table = if block.name == Some(INTERPRETER) {
            Some(Table::interpreter(if report.old { 56 } else { 64 }))
        } else {
            let code = usize::try_from(block.size).ok().and_then(|size| code(block.start, size));
            code.map(|code| Table::after_entry(&code))
        };
        unwinder.add(modules.len() + at, block.start, block.size, table);
    }
    let own = own(image);
    // The build first, then every module outside of it.
    let mut names = vec!["build".to_owned()];
    // Each function from outside is at its own place.
    let mut others: BTreeMap<String, u64> = BTreeMap::new();
    let number = |names: &mut Vec<String>, name: &str| {
        names.iter().position(|known| known == name).unwrap_or_else(|| {
            names.push(name.to_owned());
            names.len() - 1
        })
    };
    let mut outside = |names: &mut Vec<String>, name: String| {
        let next = others.len() as u64;
        (number(names, OUTSIDE), *others.entry(name).or_insert(next))
    };
    let mut samples = Samples::default();
    let mut found: BTreeMap<Vec<(usize, u64)>, (bool, u64)> = BTreeMap::new();
    for stop in stops {
        let thread = Thread { address: stop.address, registers: stop.registers, stack: &stop.stack };
        let path = unwinder.path(&thread);
        let mut places = Vec::new();
        for At { module, offset } in path.places {
            if let Some((_, name)) = modules.get(module) {
                places.push((number(&mut names, name), offset));
                continue;
            }
            let Some(block) = report.blocks.get(module - modules.len()) else { continue };
            if block.name == Some(INTERPRETER) {
                let mut found = report.interpreted(offset);
                // Where it is now is in `r13`, and what its frame says can be from the last call.
                if places.is_empty() {
                    let now = report.interpreted(stop.registers[13]);
                    found = now.filter(|&(method, _)| found.is_none_or(|(saved, _)| saved == method)).or(found);
                }
                let name = found.and_then(|(method, _)| report.name(method));
                places.push(match (name.as_deref().and_then(|name| own.get(name)), found) {
                    (Some(function), Some((_, index))) => (0, address(function, index)),
                    _ => outside(&mut names, name.unwrap_or_else(|| INTERPRETER.to_owned())),
                });
                continue;
            }
            if let Some(name) = block.name {
                // What the JVM calls Java code from is where the thread started to run it.
                if name.starts_with("StubRoutines") {
                    break;
                }
                places.push(outside(&mut names, name.to_owned()));
                continue;
            }
            // What is told of an offset is of the code before it.
            let at = block.places.partition_point(|&(before, _)| before <= offset);
            let Some((_, calls)) = block.places.get(at).or_else(|| block.places.last()) else { continue };
            for &(method, index) in calls {
                let Some(name) = report.name(method) else { continue };
                places.push(match own.get(name.as_str()) {
                    Some(function) => (0, address(function, index)),
                    None => outside(&mut names, name),
                });
            }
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
    Some((samples, paths))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image() -> Image {
        let function = Function { address: 0x1000, size: 0x20, name: Some("a.B.f()".to_owned()) };
        Image { arch: Arch::Jvm, functions: vec![function], ..Image::default() }
    }

    const REPORT: &str = "M\t1\tLa/B;\tf\t()V\nM\t2\tLx/Y;\tg\t()V\nC\t4096\t64\nP\t16\t2:3\t1:5\nP\t64\t1:9\n\
                          A\t100\t[I\t2:0\t1:7\nA\t50\tLx/Z;\nC\t9999";

    #[test]
    fn samples_in_compiled_code_with_what_was_inlined() {
        let stop = |address| Stop { address, registers: [0; 16], stack: Vec::new() };
        let code = |_, size| Some(vec![0xc3; size]);
        let stops = [stop(4100), stop(4120), stop(1)];
        let (samples, paths) = read(REPORT, &image(), &stops, Unwinder::default(), &[], code).unwrap();
        assert_eq!(samples.at, [(0x1009, 1)].into());
        assert_eq!(samples.elsewhere, [("java".to_owned(), 1), ("no module".to_owned(), 1)].into());
        assert_eq!(paths.stopped_in(), ["java".to_owned(), "no module".to_owned()].into());
    }

    #[test]
    fn the_frames_of_the_interpreter_name_their_method() {
        let report = "M\t1\tLa/B;\tf\t()V\nI\t70\t16\t1\nD\t4096\t64\tInterpreter\nD\t8192\t64\tStubRoutines (1)\n";
        // Below `rbp`: the method and the stack pointer of the caller. Above it: the return into the stubs.
        // The caller's stack pointer is at `rbp - 8`, the saved place in the bytecode at `rbp - 64`.
        let words: [u64; 10] = [77, 0, 0, 0, 0, 0, 0, 0x10_0050, 0, 8200];
        let stack: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
        let mut registers = [0; 16];
        (registers[4], registers[5]) = (0x10_0000, 0x10_0040);
        let stops = [Stop { address: 4100, registers, stack }];
        let (samples, _) = read(report, &image(), &stops, Unwinder::default(), &[], |_, _| None).unwrap();
        assert_eq!(samples.at, [(0x1007, 1)].into());
        assert!(!Report::read(report).old);
        assert!(Report::read("V\t1\n").old && !Report::read("V\t21\n").old);
    }

    #[test]
    fn allocations_go_to_the_nearest_method_of_the_build() {
        let found = allocations(REPORT, &image()).unwrap();
        assert_eq!(found[0], Allocation { at: Some(0x1007), kind: "int[]".to_owned(), bytes: 100 });
        assert_eq!(found[1], Allocation { at: None, kind: "x.Z".to_owned(), bytes: 50 });
        assert_eq!(class_name("[[Ljava/lang/Object;"), "java.lang.Object[][]");
    }
}
