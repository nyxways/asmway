//! What became of the heap memory that one call filled: bytes that nothing read before they were freed or written again.

use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;

use iced_x86::InstructionInfoFactory;

use crate::index::Index;
use crate::model::{Image, Lines};
use crate::reasons::{is_users, located, named_frames, normal};
use crate::run::cycles::grouped;
use crate::run::profile::percent;
use crate::x86::{LONGEST, Masked, REGISTER_BYTES, Running, Span, VECTOR, VECTORS};

const PAGE: u64 = 4096;
/// How far behind a pointer that the system is given pointers to more memory are looked for.
const GIVEN: usize = 128;
/// Arguments of a call of Windows that are on the stack.
const ON_STACK: u64 = 8;

/// A function that hands out or takes back heap memory, with the numbers of its arguments from 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Allocator {
    Alloc {
        size: usize,
    },
    /// The size is the product of the first two.
    Calloc,
    /// The first one says where the address of the block goes.
    PosixMemalign,
    Realloc {
        block: usize,
        size: usize,
    },
    Free {
        block: usize,
    },
}

impl Allocator {
    fn arguments(self) -> Vec<usize> {
        match self {
            Self::Alloc { size } => vec![size],
            Self::Calloc => vec![0, 1],
            Self::PosixMemalign => vec![0, 2],
            Self::Realloc { block, size } => vec![block, size],
            Self::Free { block } => vec![block],
        }
    }

    /// The heap of the system, and mimalloc and jemalloc with the names that they have in a Rust program too.
    #[must_use]
    pub fn named(name: &str, windows: bool) -> Option<Self> {
        match name {
            "RtlAllocateHeap" if windows => return Some(Self::Alloc { size: 2 }),
            "RtlReAllocateHeap" if windows => return Some(Self::Realloc { block: 2, size: 3 }),
            "RtlFreeHeap" if windows => return Some(Self::Free { block: 2 }),
            _ => {}
        }
        if let Some(name) = name.strip_prefix("mi_") {
            return Some(match name {
                "malloc" | "zalloc" | "malloc_small" | "zalloc_small" | "malloc_aligned" | "zalloc_aligned" => {
                    Self::Alloc { size: 0 }
                }
                "calloc" => Self::Calloc,
                "realloc" | "realloc_aligned" | "rezalloc" | "rezalloc_aligned" => Self::Realloc { block: 0, size: 1 },
                "free" | "free_size" | "free_aligned" | "free_size_aligned" => Self::Free { block: 0 },
                _ => return None,
            });
        }
        let jemalloc = ["_rjem_je_", "_rjem_", "je_"].iter().find_map(|start| name.strip_prefix(start));
        Some(match jemalloc.or_else(|| (!windows).then_some(name))? {
            "malloc" => Self::Alloc { size: 0 },
            "mallocx" if jemalloc.is_some() => Self::Alloc { size: 0 },
            "calloc" => Self::Calloc,
            "realloc" => Self::Realloc { block: 0, size: 1 },
            "rallocx" if jemalloc.is_some() => Self::Realloc { block: 0, size: 1 },
            "free" => Self::Free { block: 0 },
            "dallocx" | "sdallocx" if jemalloc.is_some() => Self::Free { block: 0 },
            "aligned_alloc" | "memalign" => Self::Alloc { size: 1 },
            "posix_memalign" => Self::PosixMemalign,
            _ => return None,
        })
    }
}

/// A thread before an instruction.
pub struct Moment<'a> {
    pub thread: u32,
    /// In the memory of the program.
    pub address: u64,
    /// By the numbers of `Reg`.
    pub registers: [u64; 16],
    /// The instruction of the last moment of the thread did not run yet.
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

/// Nothing is known of the byte.
const EMPTY: u32 = 0;
/// It is on the heap, and nothing read it since it was written.
const UNREAD: u32 = 1;
const READ: u32 = 2;
/// From here on it is the number of a `Value`, and this more.
const FIRST: u32 = 3;
/// Bytes of the stack or of variables that the system may read behind an address.
const BUFFER: u64 = 64 << 10;

#[derive(Debug, Clone, Copy, Default)]
struct Byte {
    state: u32,
    /// The number of the call that wrote it.
    call: u32,
}

/// The value of a byte of the heap that was moved somewhere, or came from such a one. It is used when it or a copy is.
struct Value {
    /// As a state: the value that this is a copy of, or `EMPTY`.
    from: u32,
    record: usize,
    /// It was moved on from where it is.
    taken: bool,
    used: bool,
    /// It was freed or written again, and which of them.
    gone: Option<Gone>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Gone {
    Freed,
    Overwritten,
}

struct Block {
    size: u64,
    /// Into the records.
    record: usize,
}

/// What became of a block.
struct Record {
    /// Into the places.
    place: usize,
    written: bool,
    read: bool,
    freed: bool,
}

type Pages = HashMap<u64, Box<[Byte; PAGE as usize]>>;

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
    /// Bytes of the unread ones that were moved somewhere, and nothing used the copy.
    pub copied: u64,
    /// Blocks that were filled and freed, and nothing read a byte.
    pub untouched: u64,
}

/// A call that waits for its result.
struct Asked {
    how: Allocator,
    arguments: [u64; 4],
    place: usize,
    /// The record of the block that moves.
    moves: Option<usize>,
}

struct Thread {
    /// For each byte of the registers, the state of the value in it.
    registers: Vec<u32>,
    /// The mask registers, where their values are known.
    masks: [Option<u64>; 8],
    /// The calls that have not returned: rsp before each, its address, and its number.
    calls: Vec<(u64, u64, u32)>,
    asked: Option<Asked>,
    /// What runs up to this address and rsp is not looked at.
    skips: Option<(u64, u64)>,
    rsp: u64,
    lowest: u64,
}

impl Default for Thread {
    fn default() -> Self {
        let registers = vec![EMPTY; REGISTER_BYTES];
        Self { registers, masks: [None; 8], calls: Vec::new(), asked: None, skips: None, rsp: 0, lowest: u64::MAX }
    }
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
    known: HashMap<u64, Option<Rc<Running>>>,
    factory: InstructionInfoFactory,
    /// Every thread is followed, one instruction at a time.
    all: bool,
    threads: HashMap<u32, Thread>,
    /// The one with the call.
    main: Option<u32>,
    /// How many calls there were.
    count: u32,
    blocks: BTreeMap<u64, Block>,
    records: Vec<Record>,
    values: Vec<Value>,
    pages: Pages,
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
            all: false,
            threads: HashMap::new(),
            main: None,
            count: 0,
            blocks: BTreeMap::new(),
            records: Vec::new(),
            values: Vec::new(),
            pages: HashMap::new(),
            places: Vec::new(),
            numbers: HashMap::new(),
            by_name: HashMap::new(),
            others: false,
        }
    }

    /// Every thread is given to `step`, and each goes on by one instruction.
    #[must_use]
    pub fn of_all_threads(self) -> Self {
        Self { all: true, ..self }
    }

    /// Another thread of the program runs that is not given to `step`.
    pub fn not_alone(&mut self) {
        self.others = true;
    }

    pub fn step(&mut self, moment: &Moment<'_>) -> Go {
        let mut thread = self.threads.remove(&moment.thread).unwrap_or_default();
        self.main.get_or_insert(moment.thread);
        let go = self.step_of(&mut thread, moment);
        self.threads.insert(moment.thread, thread);
        match go {
            Go::To { .. } if self.all => Go::Step,
            go => go,
        }
    }

    fn step_of(&mut self, thread: &mut Thread, moment: &Moment<'_>) -> Go {
        let [rax, _, _, _, rsp, ..] = moment.registers;
        if self.all {
            if self.steps >= self.limit {
                return Go::End;
            }
            self.steps += 1;
            if thread.skips.is_some_and(|(address, least)| moment.address != address || rsp < least) {
                return Go::Step;
            }
            thread.skips = None;
        }
        thread.rsp = rsp;
        thread.lowest = thread.lowest.min(rsp);
        while thread.calls.pop_if(|&mut (before, ..)| before <= rsp).is_some() {}
        if let Some(asked) = thread.asked.take() {
            self.answered(&asked, rax, moment);
            thread.masks = [None; 8];
            for register in self.overwritten_by_calls() {
                thread.registers.get_mut(register).into_iter().for_each(|bytes| bytes.fill(EMPTY));
            }
        }
        if let Some(&how) = self.allocators.get(&moment.address) {
            let place = self.place(&thread.calls);
            let arguments = self.arguments(&moment.registers);
            // The addresses and sizes in the registers of the arguments.
            let registers = if self.image.windows { [1, 2, 8, 9] } else { [7, 6, 2, 1] };
            for register in how.arguments().iter().filter_map(|&number| registers.get(number)) {
                self.use_register(thread, &(register * 8..register * 8 + 8));
            }
            let argument = |number: usize| arguments.get(number).copied().unwrap_or(0);
            // Another thread can get the memory before this one is back.
            if let Allocator::Free { block } = how {
                self.freed(argument(block));
            }
            let moves =
                if let Allocator::Realloc { block, .. } = how { self.blocks.get(&argument(block)) } else { None };
            let moves = moves.map(|block| block.record);
            thread.asked = Some(Asked { how, arguments, place, moves });
            return skip(thread, moment.word(rsp), rsp.wrapping_add(8));
        }
        if !self.all {
            if self.steps >= self.limit {
                return Go::End;
            }
            self.steps += 1;
        }
        let known = self.known.entry(moment.address).or_insert_with(|| {
            let mut bytes = [0; LONGEST];
            let mut got = (moment.read)(moment.address, &mut bytes);
            if got == 0 {
                // The next page may not be there.
                let rest = usize::try_from(PAGE - moment.address % PAGE).unwrap_or(LONGEST).min(LONGEST);
                got = bytes.get_mut(..rest).map_or(0, |bytes| (moment.read)(moment.address, bytes));
            }
            Running::new(bytes.get(..got).unwrap_or_default(), moment.address, &mut self.factory).map(Rc::new)
        });
        let Some(insn) = known.clone() else { return Go::Step };
        if !moment.again {
            self.run(thread, &insn, moment);
        }
        if insn.is_call() {
            self.count = self.count.wrapping_add(1);
            thread.calls.push((rsp, moment.address, self.count));
        }
        if insn.enters_system() {
            self.given(thread, moment);
        }
        if insn.repeats() { skip(thread, insn.next(), rsp) } else { Go::Step }
    }

    /// What the instruction does with the values.
    fn run(&mut self, thread: &mut Thread, insn: &Running, moment: &Moment<'_>) {
        for (number, value) in insn.new_masks(&moment.registers, &thread.masks.clone()) {
            thread.masks.get_mut(number).into_iter().for_each(|mask| *mask = value);
        }
        let mask = insn.masked.as_ref().and_then(|masked| Some((masked, (*thread.masks.get(masked.by)?)?)));
        if let Some((masked, mask)) = mask {
            return self.run_masked(thread, insn, moment, masked, mask);
        }
        for register in &insn.uses {
            self.use_register(thread, register);
        }
        let writer = Writer { address: moment.address, call: thread.calls.last().map_or(0, |&(.., number)| number) };
        let ranges = insn.ranges(&moment.registers);
        let Some(moved) = &insn.moved else {
            for range in &ranges {
                if range.around {
                    self.use_block(range.start);
                } else if range.read {
                    self.use_bytes(range.start, range.size);
                }
            }
            change(thread, &insn.changes);
            for range in ranges.iter().filter(|range| range.write) {
                self.write(range.start, range.size, writer);
            }
            return;
        };
        let read = ranges.iter().find(|range| range.read);
        let write = ranges.iter().find(|range| range.write);
        if let (None, None) = (&moved.from, &moved.to) {
            let (Some(read), Some(write)) = (read, write) else { return };
            let mut done = 0;
            while done < read.size {
                let part = (read.size - done).min(PAGE);
                let values = self.take(read.start.wrapping_add(done), part);
                self.put(write.start.wrapping_add(done), &values, writer);
                done += part;
            }
            return;
        }
        let values = match &moved.from {
            Some(register) => thread.registers.get(register.clone()).unwrap_or_default().to_vec(),
            None => read.map(|range| self.take(range.start, range.size)).unwrap_or_default(),
        };
        change(thread, &insn.changes);
        match (&moved.to, write) {
            (Some(register), _) => {
                let bytes = thread.registers.get_mut(register.clone()).into_iter().flatten();
                bytes.zip(values).for_each(|(byte, value)| *byte = value);
            }
            (None, Some(range)) => self.put(range.start, &values, writer),
            // Nobody knows where it goes.
            (None, None) => values.into_iter().for_each(|value| self.use_value(value)),
        }
    }

    fn run_masked(&mut self, thread: &mut Thread, insn: &Running, moment: &Moment<'_>, masked: &Masked, mask: u64) {
        for register in &masked.uses {
            self.use_register(thread, register);
        }
        if !masked.to_memory {
            change(thread, &insn.changes);
        }
        let by = Writer { address: moment.address, call: thread.calls.last().map_or(0, |&(.., number)| number) };
        for (first, size, address) in insn.masked_parts(masked, &moment.registers, mask) {
            let start = masked.vector.start + first;
            let register = start..start + usize::try_from(size).unwrap_or(0);
            if masked.to_memory {
                let values = thread.registers.get(register).unwrap_or_default().to_vec();
                self.put(address, &values, by);
            } else {
                let values = self.take(address, size);
                let bytes = thread.registers.get_mut(register).into_iter().flatten();
                bytes.zip(values).for_each(|(byte, value)| *byte = value);
            }
        }
    }

    fn arguments(&self, registers: &[u64; 16]) -> [u64; 4] {
        let [_, rcx, rdx, _, _, _, rsi, rdi, r8, r9, ..] = *registers;
        if self.image.windows { [rcx, rdx, r8, r9] } else { [rdi, rsi, rdx, rcx] }
    }

    /// The registers that a function need not keep.
    fn overwritten_by_calls(&self) -> impl Iterator<Item = Span> + use<> {
        let (general, vectors): (&[usize], usize) =
            if self.image.windows { (&[0, 1, 2, 8, 9, 10, 11], 6) } else { (&[0, 1, 2, 6, 7, 8, 9, 10, 11], 32) };
        let end = VECTORS + vectors * VECTOR;
        general.iter().map(|register| register * 8..register * 8 + 8).chain(std::iter::once(VECTORS..end))
    }

    fn answered(&mut self, asked: &Asked, result: u64, moment: &Moment<'_>) {
        let argument = |number: usize| asked.arguments.get(number).copied().unwrap_or(0);
        match asked.how {
            Allocator::Alloc { size } => self.allocated(result, argument(size), asked.place),
            Allocator::Calloc => self.allocated(result, argument(0).saturating_mul(argument(1)), asked.place),
            Allocator::PosixMemalign if result == 0 => {
                self.allocated(moment.word(argument(0)), argument(2), asked.place);
            }
            Allocator::PosixMemalign | Allocator::Free { .. } => {}
            Allocator::Realloc { block, size } => self.moved(argument(block), result, argument(size), asked),
        }
    }

    fn allocated(&mut self, start: u64, size: u64, place: usize) {
        if start == 0 {
            return;
        }
        // One that was freed unseen, by another thread.
        self.forget(start, size);
        self.clear(start, size);
        self.blocks.insert(start, Block { size, record: self.records.len() });
        self.records.push(Record { place, written: false, read: false, freed: false });
        if let Some(place) = self.places.get_mut(place) {
            place.blocks += 1;
        }
    }

    fn freed(&mut self, start: u64) {
        let Some(block) = self.blocks.remove(&start) else { return };
        self.lose(start, block.size, block.record);
        if let Some(record) = self.records.get_mut(block.record) {
            record.freed = true;
        }
    }

    /// The bytes go along, which is no use of them. Those past the new end are gone.
    fn moved(&mut self, from: u64, to: u64, size: u64, asked: &Asked) {
        if from == 0 {
            return self.allocated(to, size, asked.place);
        }
        // Without a result the block stays, unless its new size is nothing.
        if to == 0 {
            if size == 0 {
                self.freed(from);
            }
            return;
        }
        // Another thread can have got its memory.
        let Some(block) = self.blocks.remove(&from).filter(|block| Some(block.record) == asked.moves) else { return };
        let stays = block.size.min(size);
        self.lose(from.saturating_add(stays), block.size - stays, block.record);
        let bytes: Vec<Byte> = (0..stays).map(|at| self.byte(from.wrapping_add(at))).collect();
        self.clear(from, block.size);
        self.forget(to, size);
        self.clear(to, size);
        for (at, byte) in (0_u64..).zip(bytes) {
            self.set(to.wrapping_add(at), byte);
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

    /// The part of the bytes that is in one block, and the record of that.
    fn within(&self, start: u64, size: u64) -> Option<(usize, u64, u64)> {
        let (&at, block) = self.blocks.range(..=start).next_back()?;
        let end = start.saturating_add(size).min(at.saturating_add(block.size));
        (start < end).then_some((block.record, start, end))
    }

    fn use_register(&mut self, thread: &Thread, register: &Span) {
        for &value in thread.registers.get(register.clone()).unwrap_or_default() {
            self.use_value(value);
        }
    }

    /// The value and those that it is a copy of.
    fn use_value(&mut self, mut state: u32) {
        while let Some(value) = value_of(&mut self.values, state).filter(|value| !value.used) {
            value.used = true;
            state = value.from;
            if let Some(record) = self.records.get_mut(value.record) {
                record.read = true;
            }
        }
    }

    fn use_bytes(&mut self, start: u64, size: u64) {
        let mut values = Vec::new();
        let mut read = false;
        each(&mut self.pages, start, size, |byte| match byte.state {
            UNREAD => {
                byte.state = READ;
                read = true;
            }
            state if state >= FIRST => values.push(state),
            _ => {}
        });
        values.into_iter().for_each(|value| self.use_value(value));
        let record = self.within(start, size).filter(|_| read).and_then(|(record, ..)| self.records.get_mut(record));
        record.into_iter().for_each(|record| record.read = true);
    }

    fn use_block(&mut self, address: u64) -> bool {
        let found = self.block(address).filter(|&(start, size)| address < start.saturating_add(size));
        found.into_iter().for_each(|(start, size)| self.use_bytes(start, size));
        found.is_some()
    }

    /// The states of the values there, to put them somewhere else.
    fn take(&mut self, start: u64, size: u64) -> Vec<u32> {
        let record = self.within(start, size).map(|(record, ..)| record);
        let one = |at: u64| {
            let address = start.wrapping_add(at);
            let byte = self.byte(address);
            let state = match (byte.state, record) {
                (UNREAD, Some(record)) => {
                    let state = self.value(EMPTY, record);
                    self.set(address, Byte { state, ..byte });
                    state
                }
                (state, _) => state,
            };
            let value = value_of(&mut self.values, state).filter(|value| !value.used);
            value.map_or(EMPTY, |value| {
                value.taken = true;
                state
            })
        };
        (0..size).map(one).collect()
    }

    /// Makes one, and gives its state.
    fn value(&mut self, from: u32, record: usize) -> u32 {
        let state = u32::try_from(self.values.len()).ok().and_then(|number| number.checked_add(FIRST));
        self.values.push(Value { from, record, taken: false, used: false, gone: None });
        state.unwrap_or(READ)
    }

    /// New values, which come from no place that is known.
    fn write(&mut self, start: u64, size: u64, by: Writer) {
        if let Some((record, start, end)) = self.within(start, size) {
            self.fill(record, start, end, &[], by);
        } else {
            self.clear(start, size);
        }
    }

    fn put(&mut self, start: u64, values: &[u32], by: Writer) {
        if let Some((record, start, end)) = self.within(start, values.len() as u64) {
            return self.fill(record, start, end, values, by);
        }
        for (at, &state) in (0_u64..).zip(values) {
            self.set(start.wrapping_add(at), Byte { state, call: 0 });
        }
    }

    /// Bytes of a block, with nothing known of those that have no value.
    fn fill(&mut self, record: usize, start: u64, end: u64, values: &[u32], by: Writer) {
        // The `memset` of a library writes the ends of a block twice, as that is faster.
        let library = self.names.at(0, by.address.wrapping_add(self.shift)).is_none();
        let mut same = 0;
        let values = values.iter().copied().chain(std::iter::repeat(EMPTY));
        for (at, from) in (start..end).zip(values) {
            let old = self.byte(at);
            let mut copied_twice = false;
            let is_unused = old.state == UNREAD
                || value_of(&mut self.values, old.state).is_some_and(|old| {
                    // The same copy again, as where the two ends of a copy meet.
                    copied_twice = from != EMPTY && old.from == from;
                    !old.used
                });
            if is_unused && old.call == by.call && (library || copied_twice) {
                same += 1;
            } else {
                self.is_gone(old.state, record, Gone::Overwritten);
            }
            let state = if from == EMPTY { UNREAD } else { self.value(from, record) };
            self.set(at, Byte { state, call: by.call });
        }
        let Some(record) = self.records.get_mut(record) else { return };
        record.written = true;
        if let Some(place) = self.places.get_mut(record.place) {
            place.written += end - start - same;
        }
    }

    /// The byte of a block does not have its value any more.
    fn is_gone(&mut self, state: u32, record: usize, how: Gone) {
        if let Some(value) = value_of(&mut self.values, state) {
            // A copy can still be used.
            value.gone = Some(how);
        } else if state == UNREAD
            && let Some(place) = self.records.get(record).and_then(|record| self.places.get_mut(record.place))
        {
            place.unread += 1;
            place.overwritten += u64::from(how == Gone::Overwritten);
        }
    }

    /// The bytes of a block are not there any more.
    fn lose(&mut self, start: u64, size: u64, record: usize) {
        let mut states = Vec::new();
        each(&mut self.pages, start, size, |byte| {
            if byte.state == UNREAD || byte.state >= FIRST {
                states.push(byte.state);
            }
            *byte = Byte::default();
        });
        states.into_iter().for_each(|state| self.is_gone(state, record, Gone::Freed));
    }

    /// The system may read all that it is given, and what that points to.
    fn given(&mut self, thread: &mut Thread, moment: &Moment<'_>) {
        self.use_register(thread, &(0..VECTORS));
        // Its result, in rax.
        thread.registers.iter_mut().take(8).for_each(|byte| *byte = EMPTY);
        let [_, _, rdx, _, rsp, _, rsi, rdi, r8, r9, r10, ..] = moment.registers;
        let mut given = vec![rdx, r8, r9, r10];
        if self.image.windows {
            given.extend((0..ON_STACK).map(|at| moment.word(rsp.wrapping_add(0x28 + at * 8))));
        } else {
            given.extend([rdi, rsi]);
        }
        for address in given {
            self.use_all_behind(address);
            let mut bytes = [0; GIVEN];
            let got = (moment.read)(address, &mut bytes);
            for word in bytes.get(..got).unwrap_or_default().as_chunks::<8>().0 {
                self.use_all_behind(u64::from_le_bytes(*word));
            }
        }
    }

    fn use_all_behind(&mut self, address: u64) {
        if !self.use_block(address) {
            self.use_bytes(address, BUFFER);
        }
    }

    fn byte(&self, address: u64) -> Byte {
        let page = self.pages.get(&(address / PAGE));
        let offset = usize::try_from(address % PAGE).unwrap_or(0);
        page.and_then(|page| page.get(offset)).copied().unwrap_or_default()
    }

    fn set(&mut self, address: u64, byte: Byte) {
        let number = address / PAGE;
        if byte.state == EMPTY && !self.pages.contains_key(&number) {
            return;
        }
        let page = self.pages.entry(number).or_insert_with(|| Box::new([Byte::default(); PAGE as usize]));
        if let Some(slot) = page.get_mut(usize::try_from(address % PAGE).unwrap_or(0)) {
            *slot = byte;
        }
    }

    fn clear(&mut self, start: u64, size: u64) {
        each(&mut self.pages, start, size, |byte| *byte = Byte::default());
    }

    /// The innermost line of the user's code among the open calls, or else the innermost function of the program.
    fn place(&mut self, calls: &[(u64, u64, u32)]) -> usize {
        let own: Vec<u64> = calls.iter().rev().map(|&(_, call, _)| call.wrapping_add(self.shift)).collect();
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

    /// The code after the call can use the values that are there at its end, but for those on the stack below.
    fn use_what_stays(&mut self) {
        let threads = std::mem::take(&mut self.threads);
        let done = self.steps < self.limit;
        for (number, thread) in &threads {
            if done && Some(*number) == self.main {
                // rax, rdx, ymm0 and xmm1 can have a result.
                for register in [0..8, 16..24, VECTORS..VECTORS + 32, VECTORS + VECTOR..VECTORS + VECTOR + 16] {
                    self.use_register(thread, &register);
                }
            } else {
                self.use_register(thread, &(0..REGISTER_BYTES));
            }
        }
        let is_below = |at: u64| threads.values().any(|thread| (thread.lowest..thread.rsp).contains(&at));
        let mut stay = Vec::new();
        for (number, page) in &self.pages {
            let bytes = (number * PAGE..).zip(page.iter()).filter(|(_, byte)| byte.state >= FIRST);
            stay.extend(bytes.filter(|&(at, _)| !is_below(at)).map(|(_, byte)| byte.state));
        }
        stay.into_iter().for_each(|value| self.use_value(value));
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
        self.use_what_stays();
        for value in self.values.iter().filter(|value| !value.used) {
            let place = self.records.get(value.record).and_then(|record| self.places.get_mut(record.place));
            if let (Some(place), Some(gone)) = (place, value.gone) {
                place.unread += 1;
                place.overwritten += u64::from(gone == Gone::Overwritten);
                place.copied += u64::from(value.taken);
            }
        }
        for record in self.records.iter().filter(|record| record.freed && record.written && !record.read) {
            self.places.get_mut(record.place).into_iter().for_each(|place| place.untouched += 1);
        }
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

/// An instruction that writes.
#[derive(Clone, Copy)]
struct Writer {
    address: u64,
    call: u32,
}

fn skip(thread: &mut Thread, address: u64, rsp: u64) -> Go {
    thread.skips = Some((address, rsp));
    Go::To { address, rsp }
}

fn change(thread: &mut Thread, registers: &[Span]) {
    for register in registers {
        thread.registers.get_mut(register.clone()).into_iter().for_each(|bytes| bytes.fill(EMPTY));
    }
}

fn value_of(values: &mut [Value], state: u32) -> Option<&mut Value> {
    values.get_mut(usize::try_from(state.checked_sub(FIRST)?).ok()?)
}

/// Goes through the pages that something was written to: a block can be much larger than its use.
fn each(pages: &mut Pages, start: u64, size: u64, mut each: impl FnMut(&mut Byte)) {
    let end = start.saturating_add(size);
    let mut at = start;
    while at < end {
        let next = (at / PAGE + 1).saturating_mul(PAGE).min(end);
        if let Some(page) = pages.get_mut(&(at / PAGE)) {
            let first = usize::try_from(at % PAGE).unwrap_or(0);
            let count = usize::try_from(next - at).unwrap_or(0);
            page.iter_mut().skip(first).take(count).for_each(&mut each);
        }
        // The last page of all ends where the numbers do.
        if next <= at {
            break;
        }
        at = next;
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
        if place.copied > 0 {
            notes.push(format!("{} only copied", count(place.copied, "byte")));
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
    use iced_x86::code_asm::{
        CodeAssembler, dword_ptr, eax, edx, k1, qword_ptr, r8, rax, rcx, rdx, rsi, xmm0, xmm1, xmmword_ptr, zmm0, zmm1,
        zmmword_ptr,
    };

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
        thread: u32,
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
            self.heap.step(&Moment { thread: self.thread, address, registers, again, read: &read })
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
            let back = Go::To { address: CODE + 5, rsp: STACK };
            assert_eq!(go, if self.heap.all { Go::Step } else { back });
            self.at(CODE + 5, &[0x90], STACK, &[(0, result)], false);
        }
    }

    fn waste(play: impl Fn(&mut Script<'_>)) -> Waste {
        let image = Image {
            base: 0x40_0000,
            functions: vec![Function { address: CODE, size: 0x100, name: Some("app::fill".to_owned()) }],
            segments: vec![Segment { address: CODE, bytes: vec![0xcc; 0x100], executable: true, writable: false }],
            ..Image::default()
        };
        let names = ["malloc", "free", "realloc", "calloc"].map(|name| Allocator::named(name, false).unwrap());
        let allocators = (MALLOC..).zip(names).collect();
        let lines = Lines::default();
        let mut script =
            Script { heap: Heap::new(&image, &lines, 0x40_0000, allocators, 1000), at: CODE + 0x1000, thread: 1 };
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
            script.run(&[(1, BLOCK)], |a| a.add(eax, dword_ptr(rcx + 4)));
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
            script.run(&[(1, BLOCK + 0x800)], |a| a.add(rax, qword_ptr(rcx)));
            // Half of what is left goes with the end of the block.
            script.asks(2, [BLOCK + 0x800, 12], BLOCK);
            script.run(&[(1, BLOCK)], |a| a.add(eax, dword_ptr(rcx + 8)));
            script.asks(1, [BLOCK, 0], 0);
        });
        assert_eq!(counts(&found), [16, 4, 0, 0]);
    }

    const OTHER: u64 = BLOCK + 0x1000;

    /// Moves the first eight bytes of the block to an address.
    fn copy(script: &mut Script<'_>, to: u64) {
        script.run(&[(1, BLOCK)], |a| a.mov(rdx, qword_ptr(rcx)));
        script.run(&[(1, to)], |a| a.mov(qword_ptr(rcx), rdx));
    }

    #[test]
    fn a_copy_counts_when_it_is_used() {
        let play = |used: bool, to: u64| {
            waste(|script| {
                script.asks(0, [8, 0], BLOCK);
                script.asks(0, [8, 0], OTHER);
                script.run(&[(1, BLOCK)], |a| a.mov(qword_ptr(rcx), rdx));
                copy(script, to);
                script.asks(1, [BLOCK, 0], 0);
                if used {
                    // Half of it.
                    script.run(&[(1, to)], |a| a.mov(rax, qword_ptr(rcx)));
                    script.run(&[], |a| a.add(edx, eax));
                }
                // Then nothing is left of it on the stack.
                script.at(CODE + 0x30, &[0x48, 0xc7, 0x01, 0, 0, 0, 0], STACK, &[(1, to)], false);
                script.run(&[], |a| a.xor(edx, edx));
                script.run(&[], |a| a.xor(eax, eax));
                script.asks(1, [OTHER, 0], 0);
            })
        };
        // The second block has the copy, and a zero that nothing reads.
        let found = play(false, OTHER);
        assert_eq!((counts(&found), found.places[0].copied), ([24, 24, 8, 2], 8));
        assert!(text(&found, None).contains("8 bytes only copied, 8 bytes written again first"));
        assert_eq!(counts(&play(true, OTHER)), [24, 16, 4, 0]);
        // On the stack.
        assert_eq!(counts(&play(false, STACK + 0x40)), [8, 8, 0, 1]);
        assert_eq!(counts(&play(true, STACK + 0x40)), [8, 4, 0, 0]);
    }

    #[test]
    fn a_copy_that_stays_can_be_used_later() {
        let left = |to: u64| {
            let found = waste(|script| {
                script.asks(0, [8, 0], BLOCK);
                script.run(&[(1, BLOCK)], |a| a.mov(qword_ptr(rcx), rdx));
                copy(script, to);
                script.run(&[], |a| a.xor(edx, edx));
                script.asks(1, [BLOCK, 0], 0);
            });
            found.places[0].unread
        };
        assert_eq!(left(STACK + 0x40), 0);
        // Below the stack pointer nothing is left: the calls of the script go down by eight.
        assert_eq!(left(STACK - 8), 8);
    }

    #[test]
    fn a_copy_with_a_mask() {
        let found = waste(|script| {
            script.asks(0, [24, 0], BLOCK);
            script.asks(0, [24, 0], OTHER);
            script.run(&[(1, 0xff_ffff)], |a| a.kmovq(k1, rcx));
            script.run(&[(1, BLOCK)], |a| a.vmovdqu8(zmmword_ptr(rcx).k1(), zmm0));
            script.run(&[(1, BLOCK)], |a| a.vmovdqu8(zmm1.k1().z(), zmmword_ptr(rcx)));
            script.run(&[(1, OTHER)], |a| a.vmovdqu8(zmmword_ptr(rcx).k1(), zmm1));
            script.run(&[], |a| a.vpxor(xmm1, xmm1, xmm1));
            script.asks(1, [BLOCK, 0], 0);
            script.asks(1, [OTHER, 0], 0);
        });
        assert_eq!((counts(&found), found.places[0].copied), ([48, 48, 0, 2], 24));
    }

    #[test]
    fn two_threads() {
        let found = waste(|script| {
            script.heap.all = true;
            script.asks(0, [8, 0], BLOCK);
            script.run(&[(1, BLOCK)], |a| a.mov(qword_ptr(rcx), rdx));
            // This one is in the allocator while the other reads.
            script.at(CODE, &[0xe8, 0, 0, 0, 0], STACK, &[], false);
            script.at(MALLOC, &[], STACK - 8, &[(7, 8)], false);
            script.thread = 2;
            script.run(&[(1, BLOCK)], |a| a.add(rax, qword_ptr(rcx)));
            script.thread = 1;
            assert_eq!(script.run(&[(1, BLOCK)], |a| a.mov(qword_ptr(rcx), rdx)), Go::Step);
            script.at(CODE + 5, &[0x90], STACK, &[(0, OTHER)], false);
            script.asks(1, [BLOCK, 0], 0);
        });
        // The write in the allocator is not looked at.
        assert_eq!(counts(&found), [8, 0, 0, 0]);
        assert_eq!((found.blocks, found.kept), (2, 1));
    }

    #[test]
    fn allocators_by_name() {
        let named = |name: &str| (Allocator::named(name, true), Allocator::named(name, false));
        let free = Some(Allocator::Free { block: 0 });
        assert_eq!(named("free"), (None, free));
        assert_eq!(named("mi_free"), (free, free));
        assert_eq!(named("_rjem_sdallocx"), (free, free));
        assert_eq!(named("mallocx"), (None, None));
        assert_eq!(named("RtlFreeHeap"), (Some(Allocator::Free { block: 2 }), None));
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
