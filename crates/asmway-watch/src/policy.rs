//! How a program is sampled, the same on every system.

use std::collections::BTreeMap;
use std::time::Duration;

use crate::Module;

/// A thread that ran for less than one part in this many of the time since it was last looked at counts as waiting.
pub(crate) const RAN: u32 = 20;
pub(crate) const MODULES_EVERY: Duration = Duration::from_millis(250);
/// How soon the modules may be listed again for an address that is in none of them.
pub(crate) const MODULES_URGENT: Duration = Duration::from_millis(20);
/// How much of a stack is copied at most. Compilers and other deep recursions go past 256 KB.
pub(crate) const STACK: usize = 1 << 20;
pub(crate) const PAGE: u64 = 4096;

/// The time to the next tick. It varies by a quarter each way, so that the ticks do not beat with a period of the
/// program.
pub(crate) fn varied(interval: Duration, random: &mut u64) -> Duration {
    // Xorshift.
    *random ^= *random << 13;
    *random ^= *random >> 7;
    *random ^= *random << 17;
    let base = u64::try_from(interval.as_nanos()).unwrap_or(u64::MAX).clamp(100_000, 1 << 50);
    Duration::from_nanos(base - base / 4 + *random % (base / 2 + 1))
}

/// Whether the address is in one of the modules, which are by their base.
pub(crate) fn covered(modules: &BTreeMap<u64, Module>, address: u64) -> bool {
    modules.range(..=address).next_back().is_some_and(|(&base, module)| address - base < module.size)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_time_to_the_next_tick_varies_by_a_quarter() {
        let mut random = 1;
        let waits: Vec<_> = (0..1000).map(|_| varied(Duration::from_millis(1), &mut random).as_micros()).collect();
        assert!(waits.iter().all(|wait| (750..=1250).contains(wait)));
        assert!(waits.iter().any(|&wait| wait < 900) && waits.iter().any(|&wait| wait > 1100));
        // Very short and very long intervals.
        assert!((75..=125).contains(&varied(Duration::ZERO, &mut random).as_micros()));
        assert!(varied(Duration::MAX, &mut random) > Duration::from_secs(1));
    }

    #[test]
    fn an_address_is_in_a_module_up_to_its_size() {
        let module = Module { path: "a.dll".into(), base: 0x1000, size: 0x100 };
        let modules = BTreeMap::from([(module.base, module)]);
        assert!(!covered(&modules, 0xfff));
        assert!(covered(&modules, 0x1000));
        assert!(covered(&modules, 0x10ff));
        assert!(!covered(&modules, 0x1100));
    }
}
