//! Events that the processor counted, put on functions and loops.

use std::fmt::Write as _;

use crate::model::Image;
use crate::run::cycles::grouped;
use crate::run::profile::{FEW, Samples, listing, percent, total};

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

/// For each counter, the functions by their share of its hits, each with its loops, as text. At most `limit`
/// functions for each.
#[must_use]
pub fn text(image: &Image, counted: &[Counted], limit: usize) -> String {
    let mut out = String::new();
    for counter in counted {
        if !out.is_empty() {
            out.push('\n');
        }
        one(&mut out, image, counter, limit);
    }
    out
}

fn one(out: &mut String, image: &Image, counter: &Counted, limit: usize) {
    let interval = u128::from(counter.interval);
    let estimate = |count: u128| format!("about {}", grouped(count.saturating_mul(interval)));
    let total = total(&counter.hits);
    let events = match counter.event {
        Event::CacheMisses => "cache misses",
        Event::BranchMispredictions => "branch mispredictions",
    };
    let s = if total == 1 { "" } else { "s" };
    let _ = writeln!(
        out,
        "measured: {} {events} ({} hit{s}, one in {})",
        estimate(total),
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
    // No estimate is longer than that of all hits.
    let width = estimate(total).len();
    listing(out, image, &counter.hits, limit, &|count| {
        format!("{}  {:>width$}", percent(count, total), estimate(count))
    });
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
            text(&image, &[counted(Event::CacheMisses, 1000, hits, 0)], 10),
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
            text(&image, &counters, 10),
            "measured: about 4,096 cache misses (1 hit, one in 4,096)\n\
             1 hit was lost.\nToo few hits to compare.\n\
             100.0 %  about 4,096  other\n\
             \n\
             measured: about 0 branch mispredictions (0 hits, one in 4,096)\n\
             2,000 hits were lost.\nToo few hits to compare.\n"
        );
        assert_eq!(text(&image, &[], 10), "");
    }

    #[test]
    fn huge_numbers_do_not_overflow() {
        let image = image();
        let hits = samples(&[(0x1010, u64::MAX), (0x1009, u64::MAX)], &[("a.dll", u64::MAX)]);
        let out = text(&image, &[counted(Event::CacheMisses, u64::MAX, hits, u64::MAX)], 1);
        assert!(out.contains(" 33.3 %  "), "{out}");
    }
}
