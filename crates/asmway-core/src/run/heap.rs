//! What became of the heap memory that one call filled: bytes that nothing read before they were freed or written again.

use std::collections::{BTreeMap, HashMap};

use iced_x86::InstructionInfoFactory;

use crate::index::Index;
use crate::model::{Image, Lines};
use crate::reasons::{is_users, located, named_frames, normal};
use crate::run::cycles::grouped;
use crate::run::profile::percent;
use crate::x86::{LONGEST, Running};

const PAGE: u64 = 4096;
/// How far behind a pointer that the system is given pointers to more memory are looked for.
const GIVEN: usize = 128;
/// Arguments of a call of Windows that are on the stack.
const ON_STACK: u64 = 8;

/// A function that hands out or takes back heap memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Allocator {
    Malloc,
    Calloc,
    Realloc,
    Free,
    AlignedAlloc,
    PosixMemalign,
    HeapAlloc,
    HeapReAlloc,
    HeapFree,
}

impl Allocator {
    #[must_use]
    pub fn named(name: &str, windows: bool) -> Option<Self> {
        Some(match (name, windows) {
            ("RtlAllocateHeap", true) => Self::HeapAlloc,
            ("RtlReAllocateHeap", true) => Self::HeapReAlloc,
            ("RtlFreeHeap", true) => Self::HeapFree,
            ("malloc", false) => Self::Malloc,
            ("calloc", false) => Self::Calloc,
            ("realloc", false) => Self::Realloc,
            ("free", false) => Self::Free,
            ("aligned_alloc" | "memalign", false) => Self::AlignedAlloc,
            ("posix_memalign", false) => Self::PosixMemalign,
            _ => return None,
        })
    }
}

/// The thread before an instruction.
pub struct Moment<'a> {
    /// In the memory of the program.
    pub address: u64,
    /// By the numbers of `Reg`.
    pub registers: [u64; 16],
    /// The instruction of the last moment did not run yet.
    pub again: bool,
    /// Reads the memory of the program, and gives how many bytes it got.
    pub read: &'a dyn Fn(u64, &mut [u8]) -> usize,
}

impl Moment<'_> {
    fn word(&self, address: u64) -> u64 {
        let mut bytes = [0; 8];
        (self.read)(address, &mut bytes);
        u64::from_le_bytes(bytes)
    }
}

/// How the thread should go on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Go {
    Step,
    /// At full speed, until it is at the address with at least this rsp.
    To {
        address: u64,
        rsp: u64,
    },
    End,
}

/// What became of a byte. The number is that of the call that wrote it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Byte {
    Empty,
    Unread(u32),
    Read,
}

struct Block {
    size: u64,
    /// Into the places.
    place: usize,
    written: bool,
    read: bool,
}

/// What a place in the source asked for.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Place {
    /// `file:line in function`, or the function alone.
    pub name: String,
    pub blocks: u64,
    /// Bytes, those written again each time.
    pub written: u64,
    /// Bytes of these that nothing read.
    pub unread: u64,
    /// Bytes of those that were written again first.
    pub overwritten: u64,
    /// Blocks that were filled and freed, and nothing read a byte.
    pub untouched: u64,
}

/// A call that waits for its result.
struct Asked {
    how: Allocator,
    arguments: [u64; 4],
    place: usize,
}

/// Follows one call of a function, one instruction after the other.
pub struct Heap<'a> {
    image: &'a Image,
    lines: &'a Lines,
    names: Index<'a>,
    /// Added to an address of the program in memory, it gives one of the image.
    shift: u64,
    allocators: HashMap<u64, Allocator>,
    limit: u64,
    steps: u64,
    known: HashMap<u64, Option<Running>>,
    factory: InstructionInfoFactory,
    /// The calls that have not returned: rsp before each, its address, and its number.
    calls: Vec<(u64, u64, u32)>,
    /// How many calls there were.
    count: u32,
    asked: Option<Asked>,
    blocks: BTreeMap<u64, Block>,
    pages: HashMap<u64, Box<[Byte; PAGE as usize]>>,
    places: Vec<Place>,
    /// By the address of the call in the image.
    numbers: HashMap<u64, usize>,
    by_name: HashMap<String, usize>,
    others: bool,
}

/// What one call did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Waste {
    /// Those with the most bytes that nothing read first.
    pub places: Vec<Place>,
    pub blocks: u64,
    /// Blocks that were not freed when the call ended.
    pub kept: u64,
    /// The call went on after so many instructions.
    pub cut: Option<u64>,
    /// Other threads ran, which can have read what seems unread.
    pub others: bool,
}

impl<'a> Heap<'a> {
    /// `base` is where the program is loaded, and the addresses of the allocators are those in memory.
    #[must_use]
    pub fn new(image: &'a Image, lines: &'a Lines, base: u64, allocators: HashMap<u64, Allocator>, limit: u64) -> Self {
        Self {
            image,
            lines,
            names: Index::of_names(vec![crate::index::Source { name: "", image, lines }]),
            shift: image.base.wrapping_sub(base),
            allocators,
            limit,
            steps: 0,
            known: HashMap::new(),
            factory: InstructionInfoFactory::new(),
            calls: Vec::new(),
            count: 0,
            asked: None,
            blocks: BTreeMap::new(),
            pages: HashMap::new(),
            places: Vec::new(),
            numbers: HashMap::new(),
            by_name: HashMap::new(),
            others: false,
        }
    }

    /// Another thread of the program runs.
    pub fn not_alone(&mut self) {
        self.others = true;
    }

    pub fn step(&mut self, moment: &Moment<'_>) -> Go {
        let [rax, _, _, _, rsp, ..] = moment.registers;
        while self.calls.pop_if(|&mut (before, ..)| before <= rsp).is_some() {}
        if let Some(asked) = self.asked.take() {
            self.answered(&asked, rax, moment);
        }
        if let Some(&how) = self.allocators.get(&moment.address) {
            let place = self.place();
            self.asked = Some(Asked { how, arguments: self.arguments(&moment.registers), place });
            return Go::To { address: moment.word(rsp), rsp: rsp.wrapping_add(8) };
        }
        if self.steps >= self.limit {
            return Go::End;
        }
        self.steps += 1;
        let known = self.known.entry(moment.address).or_insert_with(|| {
            let mut bytes = [0; LONGEST];
            let mut got = (moment.read)(moment.address, &mut bytes);
            if got == 0 {
                // The next page may not be there.
                let rest = usize::try_from(PAGE - moment.address % PAGE).unwrap_or(LONGEST).min(LONGEST);
                got = bytes.get_mut(..rest).map_or(0, |bytes| (moment.read)(moment.address, bytes));
            }
            Running::new(bytes.get(..got).unwrap_or_default(), moment.address, &mut self.factory)
        });
        let Some(insn) = known else { return Go::Step };
        let (is_call, enters_system, repeats, next) =
            (insn.is_call(), insn.enters_system(), insn.repeats(), insn.next());
        let ranges = if moment.again { Vec::new() } else { insn.ranges(&moment.registers) };
        for range in ranges {
            if range.around {
                self.read_block(range.start);
                continue;
            }
            if range.read {
                self.read(range.start, range.size);
            }
            if range.write {
                self.write(range.start, range.size, moment.address);
            }
        }
        if is_call {
            self.count = self.count.wrapping_add(1);
            self.calls.push((rsp, moment.address, self.count));
        }
        if enters_system {
            self.given(moment);
        }
        if repeats { Go::To { address: next, rsp } } else { Go::Step }
    }

    fn arguments(&self, registers: &[u64; 16]) -> [u64; 4] {
        let [_, rcx, rdx, _, _, _, rsi, rdi, r8, r9, ..] = *registers;
        if self.image.windows { [rcx, rdx, r8, r9] } else { [rdi, rsi, rdx, rcx] }
    }

    fn answered(&mut self, asked: &Asked, result: u64, moment: &Moment<'_>) {
        let [first, second, third, fourth] = asked.arguments;
        match asked.how {
            Allocator::Malloc => self.allocated(result, first, asked.place),
            Allocator::Calloc => self.allocated(result, first.saturating_mul(second), asked.place),
            Allocator::AlignedAlloc => self.allocated(result, second, asked.place),
            Allocator::PosixMemalign if result == 0 => self.allocated(moment.word(first), third, asked.place),
            Allocator::PosixMemalign => {}
            Allocator::HeapAlloc => self.allocated(result, third, asked.place),
            Allocator::Free => self.freed(first),
            Allocator::HeapFree => self.freed(third),
            Allocator::Realloc => self.moved(first, result, second, asked.place),
            Allocator::HeapReAlloc => self.moved(third, result, fourth, asked.place),
        }
    }

    fn allocated(&mut self, start: u64, size: u64, place: usize) {
        if start == 0 {
            return;
        }
        // One that was freed unseen, by another thread.
        self.forget(start, size);
        self.blocks.insert(start, Block { size, place, written: false, read: false });
        if let Some(place) = self.places.get_mut(place) {
            place.blocks += 1;
        }
    }

    fn freed(&mut self, start: u64) {
        let Some(block) = self.blocks.remove(&start) else { return };
        let unread = self.unread(start, block.size);
        if let Some(place) = self.places.get_mut(block.place) {
            place.unread += unread;
            place.untouched += u64::from(block.written && !block.read);
        }
        self.clear(start, block.size);
    }

    /// The bytes go along, which is no use of them. Those past the new end are gone.
    fn moved(&mut self, from: u64, to: u64, size: u64, place: usize) {
        if from == 0 {
            return self.allocated(to, size, place);
        }
        // Without a result the block stays, unless its new size is nothing.
        if to == 0 {
            if size == 0 {
                self.freed(from);
            }
            return;
        }
        let Some(block) = self.blocks.remove(&from) else { return };
        let stays = block.size.min(size);
        let lost = self.unread(from.saturating_add(stays), block.size - stays);
        if let Some(place) = self.places.get_mut(block.place) {
            place.unread += lost;
        }
        let bytes: Vec<Byte> = (0..stays).map(|at| self.byte(from.wrapping_add(at))).collect();
        self.clear(from, block.size);
        self.forget(to, size);
        for (at, byte) in (0_u64..).zip(bytes) {
            if byte != Byte::Empty {
                self.set(to.wrapping_add(at), byte);
            }
        }
        self.blocks.insert(to, Block { size, ..block });
    }

    /// Drops what is known of blocks that a new one lies on.
    fn forget(&mut self, start: u64, size: u64) {
        while let Some((at, old)) =
            self.block(start.saturating_add(size.max(1) - 1)).filter(|(at, block)| at + block > start)
        {
            self.blocks.remove(&at);
            self.clear(at, old);
        }
    }

    /// The start and the size of the last block that starts at the address or before it.
    fn block(&self, address: u64) -> Option<(u64, u64)> {
        self.blocks.range(..=address).next_back().map(|(&start, block)| (start, block.size))
    }

    /// The part of the bytes that is in one block, and the start of that.
    fn within(&self, start: u64, size: u64) -> Option<(u64, u64, u64)> {
        let (block, length) = self.block(start)?;
        let end = start.saturating_add(size).min(block.saturating_add(length));
        (start < end).then_some((block, start, end))
    }

    fn read(&mut self, start: u64, size: u64) {
        let Some((block, start, end)) = self.within(start, size) else { return };
        if let Some(block) = self.blocks.get_mut(&block) {
            block.read = true;
        }
        for at in start..end {
            if matches!(self.byte(at), Byte::Unread(_)) {
                self.set(at, Byte::Read);
            }
        }
    }

    fn read_block(&mut self, address: u64) -> bool {
        let found = self.block(address).filter(|&(start, size)| address < start.saturating_add(size));
        found.into_iter().for_each(|(start, size)| self.read(start, size));
        found.is_some()
    }

    fn write(&mut self, start: u64, size: u64, by: u64) {
        let Some((block, start, end)) = self.within(start, size) else { return };
        // The `memset` of a library writes the ends of a block twice, as that is faster.
        let library = self.names.at(0, by.wrapping_add(self.shift)).is_none();
        let call = self.calls.last().map_or(0, |&(.., number)| number);
        let (mut again, mut same) = (0, 0);
        for at in start..end {
            if let Byte::Unread(before) = self.byte(at) {
                if library && before == call {
                    same += 1;
                } else {
                    again += 1;
                }
            }
            self.set(at, Byte::Unread(call));
        }
        let Some(block) = self.blocks.get_mut(&block) else { return };
        block.written = true;
        if let Some(place) = self.places.get_mut(block.place) {
            place.written += end - start - same;
            place.overwritten += again;
            place.unread += again;
        }
    }

    /// The system may read all that it is given, and what that points to.
    fn given(&mut self, moment: &Moment<'_>) {
        let [_, _, rdx, _, rsp, _, rsi, rdi, r8, r9, r10, ..] = moment.registers;
        let mut given = vec![rdx, r8, r9, r10];
        if self.image.windows {
            given.extend((0..ON_STACK).map(|at| moment.word(rsp.wrapping_add(0x28 + at * 8))));
        } else {
            given.extend([rdi, rsi]);
        }
        for address in given {
            self.read_block(address);
            let mut bytes = [0; GIVEN];
            let got = (moment.read)(address, &mut bytes);
            for word in bytes.get(..got).unwrap_or_default().as_chunks::<8>().0 {
                self.read_block(u64::from_le_bytes(*word));
            }
        }
    }

    fn byte(&self, address: u64) -> Byte {
        let page = self.pages.get(&(address / PAGE));
        let offset = usize::try_from(address % PAGE).unwrap_or(0);
        page.and_then(|page| page.get(offset)).copied().unwrap_or(Byte::Empty)
    }

    fn set(&mut self, address: u64, byte: Byte) {
        let page = self.pages.entry(address / PAGE).or_insert_with(|| Box::new([Byte::Empty; PAGE as usize]));
        if let Some(slot) = page.get_mut(usize::try_from(address % PAGE).unwrap_or(0)) {
            *slot = byte;
        }
    }

    /// Goes through the pages that something was written to: a block can be much larger than its use.
    fn each(&mut self, start: u64, size: u64, mut each: impl FnMut(&mut Byte)) {
        let end = start.saturating_add(size);
        let mut at = start;
        while at < end {
            let next = (at / PAGE + 1).saturating_mul(PAGE).min(end);
            if let Some(page) = self.pages.get_mut(&(at / PAGE)) {
                let first = usize::try_from(at % PAGE).unwrap_or(0);
                let count = usize::try_from(next - at).unwrap_or(0);
                page.iter_mut().skip(first).take(count).for_each(&mut each);
            }
            at = next;
        }
    }

    fn unread(&mut self, start: u64, size: u64) -> u64 {
        let mut count = 0;
        self.each(start, size, |byte| count += u64::from(matches!(byte, Byte::Unread(_))));
        count
    }

    fn clear(&mut self, start: u64, size: u64) {
        self.each(start, size, |byte| *byte = Byte::Empty);
    }

    /// The innermost line of the user's code among the open calls, or else the innermost function of the program.
    fn place(&mut self) -> usize {
        let own: Vec<u64> = self.calls.iter().rev().map(|&(_, call, _)| call.wrapping_add(self.shift)).collect();
        let is_own = |address: &&u64| self.names.at(0, **address).is_some();
        let users = |address: &&u64| {
            named_frames(self.lines, **address).iter().any(|(source, _)| is_users(&normal(&source.file)))
        };
        let Some(&call) = own.iter().find(users).or_else(|| own.iter().find(is_own)) else {
            return self.numbered("elsewhere".to_owned());
        };
        if let Some(&known) = self.numbers.get(&call) {
            return known;
        }
        let source = crate::reasons::innermost_user(self.lines, call).map(|source| located(&source));
        let name = source.unwrap_or_else(|| self.names.place(0, call));
        let number = self.numbered(name);
        self.numbers.insert(call, number);
        number
    }

    fn numbered(&mut self, name: String) -> usize {
        let next = self.places.len();
        let number = *self.by_name.entry(name.clone()).or_insert(next);
        if number == next {
            self.places.push(Place { name, ..Place::default() });
        }
        number
    }

    #[must_use]
    pub fn end(mut self) -> Waste {
        self.places.sort_by_key(|place| std::cmp::Reverse(place.unread));
        Waste {
            blocks: self.places.iter().map(|place| place.blocks).sum(),
            places: self.places,
            kept: self.blocks.len() as u64,
            cut: (self.steps >= self.limit).then_some(self.steps),
            others: self.others,
        }
    }
}

fn count(number: u64, what: &str) -> String {
    let s = if number == 1 { "" } else { "s" };
    format!("{} {what}{s}", grouped(number.into()))
}

/// The places with bytes that nothing read, at most `limit` of them.
#[must_use]
pub fn text(waste: &Waste, limit: Option<usize>) -> String {
    let mut text = String::new();
    if let Some(steps) = waste.cut {
        text.push_str(&format!("only the first {}\n", count(steps, "instruction")));
    }
    let sum = |of: fn(&Place) -> u64| waste.places.iter().map(of).sum::<u64>();
    let (written, unread) = (sum(|place| place.written), sum(|place| place.unread));
    text.push_str(&format!(
        "heap: {}, {} written, {} of them never read\n",
        count(waste.blocks, "block"),
        count(written, "byte"),
        grouped(unread.into())
    ));
    if waste.kept > 0 {
        text.push_str(&format!("{} not freed yet, so not judged\n", count(waste.kept, "block")));
    }
    if waste.others {
        text.push_str("other threads ran too, and what they read is not seen\n");
    }
    let places: Vec<&Place> = waste.places.iter().filter(|place| place.unread > 0).collect();
    let shown = places.get(..limit.unwrap_or(places.len())).unwrap_or(&places);
    if !shown.is_empty() {
        text.push_str("\n  never read  of written\n");
    }
    for place in shown {
        let share = percent(place.unread.into(), place.written.into());
        text.push_str(&format!("{:>12}     {share}  {}\n", grouped(place.unread.into()), place.name));
        let mut notes = Vec::new();
        if place.untouched > 0 {
            notes.push(format!("{} of {} never read", grouped(place.untouched.into()), count(place.blocks, "block")));
        }
        if place.overwritten > 0 {
            notes.push(format!("{} written again first", count(place.overwritten, "byte")));
        }
        if !notes.is_empty() {
            text.push_str(&format!("{:27}{}\n", "", notes.join(", ")));
        }
    }
    if places.len() > shown.len() {
        text.push_str(&format!("{} more; --all shows them\n", places.len() - shown.len()));
    }
    text
}

#[cfg(test)]
mod tests {
    use iced_x86::IcedError;
    use iced_x86::code_asm::{CodeAssembler, dword_ptr, eax, qword_ptr, r8, rax, rcx, rdx, rsi, xmm0, xmmword_ptr};

    use super::*;
    use crate::model::{Function, Segment};

    const CODE: u64 = 0x40_1000;
    const MALLOC: u64 = 0x7000_0000;
    const STACK: u64 = 0x9000;
    const BLOCK: u64 = 0x10_0000;

    /// One moment: an instruction, and what rax, rcx, rdx, rsi and rdi are before it.
    struct Script<'a> {
        heap: Heap<'a>,
        at: u64,
    }

    impl Script<'_> {
        fn at(&mut self, address: u64, code: &[u8], rsp: u64, set: &[(usize, u64)], again: bool) -> Go {
            let mut registers = [0; 16];
            registers[4] = rsp;
            set.iter().for_each(|&(number, value)| registers[number] = value);
            let read = |from: u64, bytes: &mut [u8]| {
                bytes.fill(0);
                if from == address {
                    let count = code.len().min(bytes.len());
                    bytes[..count].copy_from_slice(&code[..count]);
                }
                // The top of the stack, and what the system is given behind a pointer.
                for (place, word) in [(STACK - 8, CODE + 5), (0x5000, BLOCK + 8)] {
                    if from == place && bytes.len() >= 8 {
                        bytes[..8].copy_from_slice(&word.to_le_bytes());
                    }
                }
                bytes.len()
            };
            self.heap.step(&Moment { address, registers, again, read: &read })
        }

        fn run(&mut self, set: &[(usize, u64)], code: impl Fn(&mut CodeAssembler) -> Result<(), IcedError>) -> Go {
            // A new address, as code is read once.
            self.at += 0x10;
            let mut a = CodeAssembler::new(64).unwrap();
            code(&mut a).unwrap();
            let bytes = a.assemble(self.at).unwrap();
            self.at(self.at, &bytes, STACK, set, false)
        }

        /// A call of an allocator, whose result the next moment has.
        fn asks(&mut self, which: u64, arguments: [u64; 2], result: u64) {
            let call = [0xe8, 0, 0, 0, 0];
            assert_eq!(self.at(CODE, &call, STACK, &[], false), Go::Step);
            let [first, second] = arguments;
            let go = self.at(MALLOC + which, &[], STACK - 8, &[(7, first), (6, second)], false);
            assert_eq!(go, Go::To { address: CODE + 5, rsp: STACK });
            self.run(&[(0, result)], |a| a.nop());
        }
    }

    fn waste(play: impl Fn(&mut Script<'_>)) -> Waste {
        let image = Image {
            base: 0x40_0000,
            functions: vec![Function { address: CODE, size: 0x100, name: Some("app::fill".to_owned()) }],
            segments: vec![Segment { address: CODE, bytes: vec![0xcc; 0x100], executable: true, writable: false }],
            ..Image::default()
        };
        let names = [Allocator::Malloc, Allocator::Free, Allocator::Realloc, Allocator::Calloc];
        let allocators = (MALLOC..).zip(names).collect();
        let lines = Lines::default();
        let mut script = Script { heap: Heap::new(&image, &lines, 0x40_0000, allocators, 1000), at: CODE + 0x1000 };
        play(&mut script);
        script.heap.end()
    }

    /// Bytes written, unread and written again first, and the blocks that nothing read.
    fn counts(waste: &Waste) -> [u64; 4] {
        let place = &waste.places[0];
        assert_eq!(place.name, "app::fill");
        [place.written, place.unread, place.overwritten, place.untouched]
    }

    #[test]
    fn what_is_read_and_what_is_not() {
        let found = waste(|script| {
            script.asks(0, [32, 0], BLOCK);
            script.run(&[(1, BLOCK)], |a| a.movups(xmmword_ptr(rcx), xmm0));
            script.run(&[(1, BLOCK)], |a| a.movups(xmmword_ptr(rcx + 16), xmm0));
            script.run(&[(1, BLOCK)], |a| a.mov(eax, dword_ptr(rcx + 4)));
            script.asks(1, [BLOCK, 0], 0);
        });
        assert_eq!(counts(&found), [32, 28, 0, 0]);
        assert_eq!((found.blocks, found.kept), (1, 0));
    }

    #[test]
    fn a_block_that_is_filled_twice_for_nothing() {
        let found = waste(|script| {
            script.asks(3, [2, 8], BLOCK);
            // rcx turns of eight bytes at once.
            let go = script.run(&[(1, 2), (7, BLOCK)], |a| a.rep().stosq());
            assert_eq!(go, Go::To { address: script.at + 3, rsp: STACK });
            assert_eq!(script.at(CODE + 0x30, &[0x48, 0x89, 0x11], STACK, &[(1, BLOCK)], false), Go::Step);
            script.asks(1, [BLOCK, 0], 0);
        });
        assert_eq!(counts(&found), [24, 24, 8, 1]);
        let lines = "heap: 1 block, 24 bytes written, 24 of them never read\n\n  never read  of written\n";
        let row = "          24     100.0 %  app::fill\n";
        let note = format!("{:27}1 of 1 block never read, 8 bytes written again first\n", "");
        assert_eq!(text(&found, None), format!("{lines}{row}{note}"));
    }

    #[test]
    fn bytes_go_along_to_a_new_place() {
        let found = waste(|script| {
            script.asks(0, [16, 0], BLOCK);
            script.run(&[(1, BLOCK)], |a| a.movups(xmmword_ptr(rcx), xmm0));
            script.asks(2, [BLOCK, 64], BLOCK + 0x800);
            script.run(&[(1, BLOCK + 0x800)], |a| a.mov(rax, qword_ptr(rcx)));
            // Half of what is left goes with the end of the block.
            script.asks(2, [BLOCK + 0x800, 12], BLOCK);
            script.run(&[(1, BLOCK)], |a| a.mov(eax, dword_ptr(rcx + 8)));
            script.asks(1, [BLOCK, 0], 0);
        });
        assert_eq!(counts(&found), [16, 4, 0, 0]);
    }

    #[test]
    fn what_the_system_is_given_is_read() {
        for given in [BLOCK, 0x5000] {
            let found = waste(|script| {
                script.asks(0, [16, 0], BLOCK);
                script.run(&[(1, BLOCK)], |a| a.movups(xmmword_ptr(rcx), xmm0));
                script.run(&[(6, given)], |a| a.syscall());
                script.asks(1, [BLOCK, 0], 0);
            });
            assert_eq!(counts(&found), [16, 0, 0, 0]);
        }
    }

    #[test]
    fn what_is_still_there_at_the_end() {
        let found = waste(|script| {
            script.asks(0, [16, 0], BLOCK);
            script.run(&[(1, BLOCK)], |a| a.mov(qword_ptr(rcx), rdx));
            // Not on the heap.
            script.run(&[(6, STACK)], |a| a.mov(qword_ptr(rsi), r8));
            script.heap.not_alone();
        });
        assert_eq!(counts(&found), [8, 0, 0, 0]);
        assert_eq!(
            text(&found, None),
            "heap: 1 block, 8 bytes written, 0 of them never read\n1 block not freed yet, so not judged\n\
             other threads ran too, and what they read is not seen\n"
        );
    }

    #[test]
    fn a_library_writes_an_end_twice() {
        let found = waste(|script| {
            script.asks(0, [16, 0], BLOCK);
            script.run(&[(1, BLOCK)], |a| a.movups(xmmword_ptr(rcx), xmm0));
            script.run(&[(1, BLOCK)], |a| a.mov(qword_ptr(rcx + 8), rdx));
            script.asks(1, [BLOCK, 0], 0);
        });
        assert_eq!(counts(&found), [16, 16, 0, 1]);
    }

    #[test]
    fn an_instruction_that_comes_again_counts_once() {
        let found = waste(|script| {
            script.asks(0, [16, 0], BLOCK);
            let store = [0x48, 0x89, 0x11];
            for again in [false, true] {
                script.at(CODE + 0x20, &store, STACK, &[(1, BLOCK)], again);
            }
            script.asks(1, [BLOCK, 0], 0);
        });
        assert_eq!(counts(&found), [8, 8, 0, 1]);
    }
}
