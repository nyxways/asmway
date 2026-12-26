//! Events that the processor counted, put on functions and loops.

use std::fmt::Write as _;

use crate::model::{Image, Lines};
use crate::run::cycles::grouped;
use crate::run::profile::{Columns, FEW, Samples, listing, percent, total};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    CacheMisses,
    BranchMispredictions,
}

/// The hits of one counter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Counted {
    pub event: Event,
    /// One hit for this many events.
    pub interval: u64,
    pub hits: Samples,
    /// Hits that the system dropped. They are not in `hits`.
    pub lost: u64,
}

/// A share below this many percent is said. The clocks that it comes from do not agree to the last percent.
const WHOLE: u8 = 95;

/// For each counter, the functions by their share of its hits, each with its loops, as text. At most `limit`
/// functions for each. `share` is how much of the run was counted, in percent, where that is known.
#[must_use]
pub fn text(image: &Image, lines: &Lines, counted: &[Counted], share: Option<u8>, limit: usize) -> String {
    let mut out = String::new();
    if let Some(share) = share.filter(|&share| share < WHOLE) {
        let _ = writeln!(
            out,
            "The processor stopped counting on the way: only {share} % of the run is in these counts. Run it again."
        );
    }
    for (index, counter) in counted.iter().enumerate() {
        if index > 0 {
            out.push('\n');
        }
        one(&mut out, image, lines, counter, limit);
    }
    out
}

struct Estimates {
    total: u128,
    interval: u128,
}

impl Estimates {
    fn of(&self, count: u128) -> String {
        format!("about {}", grouped(count.saturating_mul(self.interval)))
    }
}

impl Columns for Estimates {
    fn function(&self, count: u128, _name: &str) -> String {
        self.part(count)
    }

    fn part(&self, count: u128) -> String {
        // No estimate is longer than that of all hits.
        let width = self.of(self.total).len();
        format!("{}  {:>width$}", percent(count, self.total), self.of(count))
    }
}

fn one(out: &mut String, image: &Image, lines: &Lines, counter: &Counted, limit: usize) {
    let interval = u128::from(counter.interval);
    let total = total(&counter.hits);
    let estimates = Estimates { total, interval };
    let events = match counter.event {
        Event::CacheMisses => "cache misses",
        Event::BranchMispredictions => "branch mispredictions",
    };
    let s = if total == 1 { "" } else { "s" };
    let _ = writeln!(
        out,
        "measured: {} {events} ({} hit{s}, one in {})",
        estimates.of(total),
        grouped(total),
        grouped(interval)
    );
    if counter.lost > 0 {
        let hits = if counter.lost == 1 { "hit was" } else { "hits were" };
        let _ = writeln!(out, "{} {hits} lost.", grouped(counter.lost.into()));
    }
    if total < FEW {
        out.push_str("Too few hits to compare.\n");
    }
    listing(out, image, lines, &counter.hits, limit, &estimates);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::run::profile::tests::{image, samples};
    use crate::{describe, diff};

    fn counted(event: Event, interval: u64, hits: Samples, lost: u64) -> Counted {
        Counted { event, interval, hits, lost }
    }

    #[test]
    fn estimates_beside_the_shares() {
        let image = image();
        let hits = samples(&[(0x1002, 60), (0x1005, 20), (0x100b, 10), (0x100c, 5)], &[("ntdll.dll", 5)]);
        let shape = describe::shape(diff::body(&image, &image.functions[0]).shapes.first().unwrap());
        let colon = if shape.is_empty() { "" } else { ": " };
        assert_eq!(
            text(&image, &Lines::default(), &[counted(Event::CacheMisses, 1000, hits, 0)], Some(95), 10),
            format!(
                "measured: about 100,000 cache misses (100 hits, one in 1,000)\n \
                 95.0 %   about 95,000  kernel\n   80.0 %   about 80,000  loop at 0x1002{colon}{shape}\n\
                 Other modules:\n  5.0 %    about 5,000  ntdll.dll\n"
            )
        );
    }

    #[test]
    fn one_block_for_each_counter_with_the_lost_and_the_few() {
        let image = image();
        let counters = [
            counted(Event::CacheMisses, 4096, samples(&[(0x1010, 1)], &[]), 1),
            counted(Event::BranchMispredictions, 4096, Samples::default(), 2000),
        ];
        assert_eq!(
            text(&image, &Lines::default(), &counters, None, 10),
            "measured: about 4,096 cache misses (1 hit, one in 4,096)\n\
             1 hit was lost.\nToo few hits to compare.\n\
             100.0 %  about 4,096  other\n\
             \n\
             measured: about 0 branch mispredictions (0 hits, one in 4,096)\n\
             2,000 hits were lost.\nToo few hits to compare.\n"
        );
        assert_eq!(text(&image, &Lines::default(), &[], None, 10), "");
        assert_eq!(
            text(&image, &Lines::default(), &[], Some(94), 10),
            "The processor stopped counting on the way: only 94 % of the run is in these counts. Run it again.\n"
        );
    }

    #[test]
    fn huge_numbers_do_not_overflow() {
        let image = image();
        let hits = samples(&[(0x1010, u64::MAX), (0x1009, u64::MAX)], &[("a.dll", u64::MAX)]);
        let out = text(&image, &Lines::default(), &[counted(Event::CacheMisses, u64::MAX, hits, u64::MAX)], None, 1);
        assert!(out.contains(" 33.3 %  "), "{out}");
    }
}
