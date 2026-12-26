//! The caches of the processors.

use std::collections::BTreeMap;
use std::fs;

use super::process::fastest;
use crate::{CacheLevel, WatchError};

pub(crate) fn caches() -> Result<Vec<CacheLevel>, WatchError> {
    let core = fastest().and_then(|cores| cores.first().copied()).unwrap_or_default();
    let mut found = Vec::new();
    for index in 0..16 {
        let read = |name: &str| {
            fs::read_to_string(format!("/sys/devices/system/cpu/cpu{core}/cache/index{index}/{name}")).ok()
        };
        found.extend(cache(read));
    }
    let levels = levels(found);
    // The system does not say what went wrong, only that there is nothing: 2 is a missing file.
    if levels.is_empty() { Err(WatchError::Failed("read the caches", libc::ENOENT as u32)) } else { Ok(levels) }
}

/// `None` for an instruction cache, and for one of which too little is said.
fn cache(read: impl Fn(&str) -> Option<String>) -> Option<CacheLevel> {
    let number = |name| read(name)?.trim().parse::<u32>().ok();
    if !matches!(read("type")?.trim(), "Data" | "Unified") {
        return None;
    }
    let size = read("size")?;
    let bytes = match size.trim() {
        size if size.ends_with('K') => size.trim_end_matches('K').parse::<u64>().ok()?.checked_mul(1 << 10)?,
        size if size.ends_with('M') => size.trim_end_matches('M').parse::<u64>().ok()?.checked_mul(1 << 20)?,
        size => size.parse().ok()?,
    };
    let line = number("coherency_line_size").filter(|&line| line > 0)?;
    // 0 stands for a fully associative cache.
    let ways = match number("ways_of_associativity")? {
        0 => u32::try_from(bytes / u64::from(line)).ok()?,
        ways => ways,
    };
    let level = u8::try_from(number("level")?).ok()?;
    (bytes > 0 && ways > 0 && level > 0).then_some(CacheLevel { level, bytes, ways, line })
}

fn levels(found: Vec<CacheLevel>) -> Vec<CacheLevel> {
    found.into_iter().map(|cache| (cache.level, cache)).collect::<BTreeMap<_, _>>().into_values().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn from(kind: &str, level: &str, size: &str, ways: &str, line: &str) -> Option<CacheLevel> {
        cache(|name| {
            let text = match name {
                "type" => kind,
                "level" => level,
                "size" => size,
                "ways_of_associativity" => ways,
                "coherency_line_size" => line,
                _ => return None,
            };
            Some(format!("{text}\n"))
        })
    }

    #[test]
    fn what_the_system_says_of_a_cache() {
        let expected = CacheLevel { level: 1, bytes: 48 << 10, ways: 12, line: 64 };
        assert_eq!(from("Data", "1", "48K", "12", "64"), Some(expected));
        let whole = CacheLevel { level: 2, bytes: 2 << 20, ways: 32768, line: 64 };
        assert_eq!(from("Unified", "2", "2M", "0", "64"), Some(whole));
        assert_eq!(from("Instruction", "1", "32K", "8", "64"), None);
        assert_eq!(from("Data", "1", "32K", "8", "0"), None);
        assert_eq!(from("Data", "1", "K", "8", "64"), None);
        assert_eq!(from("Data", "0", "32K", "8", "64"), None);
    }

    #[test]
    fn the_nearest_comes_first() {
        let cache = |level| CacheLevel { level, bytes: 1, ways: 1, line: 1 };
        assert_eq!(levels(vec![cache(3), cache(1), cache(2)]), [cache(1), cache(2), cache(3)]);
    }
}
