//! Counts events of the processor with `perf_event_open`.
//!
//! Its manual page and `include/uapi/linux/perf_event.h` of Linux describe what is used here.

use std::fs::File;
use std::io::Read as _;
use std::os::fd::{AsRawFd as _, FromRawFd as _};
use std::ptr::null_mut;
use std::sync::atomic::{AtomicU64, Ordering};

use libc::pid_t;

use super::process::{failed, last_error, list};
use crate::{Counter, Counts, Event, WatchError};

/// Events between two hits.
const EVERY: u64 = 65_536;

const HARDWARE: u32 = 0;
const EVENTS: [(Event, Source); 2] = [
    (Event::CacheMisses, Source { kind: HARDWARE, number: 3, every: EVERY }),
    (Event::BranchMispredictions, Source { kind: HARDWARE, number: 5, every: EVERY }),
];

/// `PERF_ATTR_SIZE_VER0`.
const ATTRIBUTES: usize = 64;
/// The address, the process and thread, and which counter it was, first.
const SAMPLE: u64 = 1 | 1 << 1 | 1 << 16;
/// For how long it was wanted, and for how long it counted.
const TIMES: u64 = 1 | 1 << 1;
/// Off, for new threads too, not in the system or below it, and on when the program is entered.
const FLAGS: u64 = 1 | 1 << 1 | 1 << 5 | 1 << 6 | 1 << 12;
const CLOSE_ON_EXEC: usize = 1 << 3;
const GET_ID: u64 = 0x8008_2407;
const SET_OUTPUT: u64 = 0x2405;
const LOST: u32 = 2;
const HIT: u32 = 9;

const PAGE: usize = 4096;
/// Bytes for the records of one processor. A power of two.
const ROOM: usize = 64 * PAGE;
/// Where the first page says how far the system has written and we have read.
const HEAD: usize = 1024;
const TAIL: usize = 1032;

#[derive(Debug, Clone, Copy)]
struct Source {
    kind: u32,
    number: u64,
    every: u64,
}

/// The records of one processor.
struct Ring(*mut u8);

impl Ring {
    fn new(file: &File) -> Result<Self, WatchError> {
        let rights = libc::PROT_READ | libc::PROT_WRITE;
        // SAFETY: a new mapping of the file, at a place that the system picks.
        let start = unsafe { libc::mmap(null_mut(), PAGE + ROOM, rights, libc::MAP_SHARED, file.as_raw_fd(), 0) };
        if start == libc::MAP_FAILED { Err(failed("read the counters")) } else { Ok(Self(start.cast())) }
    }

    /// Takes the bytes that the system has written since the last time.
    fn take(&mut self, into: &mut Vec<u8>) {
        // SAFETY: both words are in the first page, on a multiple of 8, and the system uses them as atomic ones.
        let (head, tail) = unsafe { (&*self.0.add(HEAD).cast::<AtomicU64>(), &*self.0.add(TAIL).cast::<AtomicU64>()) };
        let (end, start) = (head.load(Ordering::Acquire), tail.load(Ordering::Relaxed));
        let count = usize::try_from(end.wrapping_sub(start)).unwrap_or(ROOM).min(ROOM);
        let from = start as usize % ROOM;
        let first = count.min(ROOM - from);
        for (at, count) in [(from, first), (0, count - first)] {
            // SAFETY: the range is in the pages after the first one, and the system does not write there before the tail is
            // moved.
            into.extend(unsafe { std::slice::from_raw_parts(self.0.add(PAGE + at), count) });
        }
        tail.store(end, Ordering::Release);
    }
}

impl Drop for Ring {
    fn drop(&mut self) {
        // SAFETY: the mapping is ours and is not used after this.
        unsafe { libc::munmap(self.0.cast(), PAGE + ROOM) };
    }
}

struct Opened {
    file: File,
    processor: u32,
    /// Records have it.
    id: u64,
    /// In `Counting::counters`.
    place: usize,
}

pub(super) struct Counting {
    process: u32,
    rings: Vec<Ring>,
    /// One for each event and processor.
    files: Vec<Opened>,
    counters: Vec<Counter>,
}

impl Counting {
    /// Counts from when the process enters its program.
    pub(super) fn start(process: pid_t) -> Result<Self, WatchError> {
        Self::start_with(process, &EVENTS)
    }

    fn start_with(process: pid_t, events: &[(Event, Source)]) -> Result<Self, WatchError> {
        let mut counting = Self { process: process as u32, rings: Vec::new(), files: Vec::new(), counters: Vec::new() };
        // WHY: the counters of new threads can only write into memory of ours when each is for one processor.
        let processors = list("/sys/devices/system/cpu/online").unwrap_or_else(|| vec![0]);
        let mut why = libc::ENOENT as u32;
        for &(event, source) in events {
            let mut files = Vec::new();
            for &processor in &processors {
                match open(process, processor, source) {
                    Ok(file) => files.push((processor, file)),
                    Err(code) => why = code,
                }
            }
            if files.is_empty() {
                continue;
            }
            let place = counting.counters.len();
            counting.counters.push(Counter { event, interval: source.every, hits: Vec::new(), lost: 0 });
            for (processor, file) in files {
                counting.add(processor, file, place)?;
            }
        }
        if counting.counters.is_empty() { Err(refused(why)) } else { Ok(counting) }
    }

    fn add(&mut self, processor: u32, file: File, place: usize) -> Result<(), WatchError> {
        let mut id = 0_u64;
        // SAFETY: the call writes one word.
        if unsafe { libc::ioctl(file.as_raw_fd(), GET_ID as _, &mut id) } == -1 {
            return Err(failed("read the counters"));
        }
        // The first event of a processor holds the memory that the others write into too.
        match self.files.iter().find(|other| other.processor == processor) {
            None => self.rings.push(Ring::new(&file)?),
            Some(other) => {
                // SAFETY: both files are counters for the same process and processor.
                if unsafe { libc::ioctl(file.as_raw_fd(), SET_OUTPUT as _, other.file.as_raw_fd()) } == -1 {
                    return Err(failed("read the counters"));
                }
            }
        }
        self.files.push(Opened { file, processor, id, place });
        Ok(())
    }

    /// Takes what was counted so far, before the room for it is full.
    pub(super) fn collect(&mut self) {
        let mut bytes = Vec::new();
        for ring in &mut self.rings {
            bytes.clear();
            ring.take(&mut bytes);
            let mut rest = bytes.as_slice();
            while let Some((record, after)) = next(rest) {
                rest = after;
                let (id, address, count) = match record {
                    Record::Hit { id, address, process } if process == self.process => (id, Some(address), 0),
                    Record::Lost { id, count } => (id, None, count),
                    _ => continue,
                };
                let place = self.files.iter().find(|own| own.id == id).map(|own| own.place);
                if let Some(counter) = place.and_then(|place| self.counters.get_mut(place)) {
                    counter.hits.extend(address);
                    counter.lost += count;
                }
            }
        }
    }

    /// Ends the count, after the process has ended.
    pub(super) fn finish(mut self) -> Counts {
        self.collect();
        let mut times = Vec::new();
        for Opened { file, place, .. } in &mut self.files {
            let mut words = [0; 24];
            if file.read_exact(&mut words).is_ok() {
                times.push((*place, number(&words, 8), number(&words, 16)));
            }
        }
        let share =
            (0..self.counters.len()).filter_map(|place| share(times.iter().filter(|time| time.0 == place))).min();
        Counts { counters: self.counters, share }
    }
}

/// How much of the time an event was counted, in percent. The system wants an event of a process on every processor all
/// the time, and counts it only on the one where the process is.
fn share<'a>(times: impl Iterator<Item = &'a (usize, u64, u64)>) -> Option<u8> {
    let (wanted, counted) =
        times.fold((0, 0_u128), |(wanted, counted), time| (time.1.max(wanted), counted + u128::from(time.2)));
    let percent = (counted * 100).checked_div(wanted.into())?;
    Some(u8::try_from(percent.min(100)).unwrap_or(100))
}

fn open(process: pid_t, processor: u32, source: Source) -> Result<File, u32> {
    let kind = u64::from(source.kind) | (ATTRIBUTES as u64) << 32;
    let attributes: [u64; ATTRIBUTES / 8] = [kind, source.number, source.every, SAMPLE, TIMES, FLAGS, 0, 0];
    // SAFETY: the attributes have the size that they say, and no group is named.
    let file =
        unsafe { libc::syscall(libc::SYS_perf_event_open, attributes.as_ptr(), process, processor, -1, CLOSE_ON_EXEC) };
    match i32::try_from(file) {
        // SAFETY: a file that the call has just opened for us.
        Ok(file) if file >= 0 => Ok(unsafe { File::from_raw_fd(file) }),
        _ => Err(last_error()),
    }
}

fn refused(code: u32) -> WatchError {
    match i32::try_from(code) {
        Ok(libc::EACCES | libc::EPERM) => WatchError::NotAllowed,
        Ok(libc::ENOENT | libc::ENODEV | libc::EOPNOTSUPP) => WatchError::NoCounters,
        _ => WatchError::Failed("choose the counters", code),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Record {
    Hit { id: u64, address: u64, process: u32 },
    Lost { id: u64, count: u64 },
    Other,
}

fn number(bytes: &[u8], at: usize) -> u64 {
    bytes.get(at..).and_then(<[u8]>::first_chunk).map(|word| u64::from_le_bytes(*word)).unwrap_or_default()
}

/// The first record, and what follows it.
fn next(bytes: &[u8]) -> Option<(Record, &[u8])> {
    let header = bytes.first_chunk::<8>().map(|word| u64::from_le_bytes(*word))?;
    let (kind, size) = (header as u32, (header >> 48) as usize);
    let (record, rest) = bytes.split_at_checked(size).filter(|_| size >= 8)?;
    let record = match kind {
        HIT => Record::Hit { id: number(record, 8), address: number(record, 16), process: number(record, 24) as u32 },
        LOST => Record::Lost { id: number(record, 8), count: number(record, 16) },
        _ => Record::Other,
    };
    Some((record, rest))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::system::process::Process;
    use crate::system::process::tests::busy;

    #[test]
    fn records_are_read_one_after_the_other() {
        let record = |kind: u64, words: &[u64]| -> Vec<u8> {
            let header = kind | (words.len() as u64 * 8 + 8) << 48;
            [header].iter().chain(words).flat_map(|word| word.to_le_bytes()).collect()
        };
        let bytes = [record(9, &[7, 0x1234, 5 | 6 << 32]), record(1, &[0]), record(2, &[7, 30])].concat();
        let (hit, rest) = next(&bytes).unwrap();
        assert_eq!(hit, Record::Hit { id: 7, address: 0x1234, process: 5 });
        let (other, rest) = next(rest).unwrap();
        assert_eq!(other, Record::Other);
        assert_eq!(next(rest).unwrap(), (Record::Lost { id: 7, count: 30 }, &[][..]));
        assert!(next(&[]).is_none());
        assert!(next(&[0; 16]).is_none());
        assert!(next(&bytes[..20]).is_none());
    }

    #[test]
    fn the_share_that_was_counted() {
        assert_eq!(share([(0, 100, 60), (0, 100, 40)].iter()), Some(100));
        assert_eq!(share([(0, 100, 20), (0, 100, 0)].iter()), Some(20));
        assert_eq!(share([(0, 100, 101)].iter()), Some(100));
        assert_eq!(share([(0, 0, 0)].iter()), None);
    }

    #[test]
    fn what_the_system_refuses() {
        assert_eq!(refused(libc::EACCES as u32), WatchError::NotAllowed);
        assert_eq!(refused(libc::ENOENT as u32), WatchError::NoCounters);
        assert_eq!(refused(libc::EINVAL as u32), WatchError::Failed("choose the counters", 22));
    }

    /// Virtual machines often have no counters of the processor, so this counts with a clock of the system.
    #[test]
    fn hits_of_a_run_are_collected() {
        const SOFTWARE: u32 = 1;
        // The clocks of the processor and of the task, in nanoseconds.
        let clock = |number| Source { kind: SOFTWARE, number, every: 1_000_000 };
        let events = [(Event::CacheMisses, clock(0)), (Event::BranchMispredictions, clock(1))];
        let mut process = Process::start_traced(&busy()).unwrap();
        let mut counting = match Counting::start_with(process.id(), &events) {
            // As in many containers.
            Err(WatchError::NotAllowed) => return,
            counting => counting.unwrap(),
        };
        process.enter().unwrap();
        process.go_on(process.id(), 0);
        let time = process.finish().unwrap().as_millis() as usize;
        counting.collect();
        let counts = counting.finish();
        assert_eq!(counts.counters.len(), 2);
        for counter in &counts.counters {
            let hits = counter.hits.len();
            assert!((5..=time * 2).contains(&hits), "{hits} hits in {time} ms");
            assert_eq!(counter.lost, 0);
            assert!(counter.hits.iter().all(|&hit| hit > 0 && hit < 1 << 47));
        }
        assert!(counts.share.is_some_and(|share| share >= 90), "{:?}", counts.share);
    }
}
