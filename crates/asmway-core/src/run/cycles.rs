//! Whether one build takes fewer cycles than another.

/// With fewer runs of a side, resampling them shows too little of the noise.
pub(super) const FEWEST_RUNS: usize = 5;
const ROUNDS: usize = 2000;
const SEED: u64 = 0x5EED;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Comparison {
    /// Medians.
    pub old: u64,
    pub new: u64,
    /// The range that holds the change of the median, in percent of the old one, with 95 % confidence.
    pub low: f64,
    pub high: f64,
}

/// Each value is the cycles of one run. `None`: a side has no runs.
///
/// The range is from minus to plus infinity when a side has fewer than 5 runs or the old median is 0.
#[must_use]
pub fn compare(old: &[u64], new: &[u64]) -> Option<Comparison> {
    let old_median = median(&mut old.to_vec())?;
    let new_median = median(&mut new.to_vec())?;
    let unknown = Comparison { old: old_median, new: new_median, low: f64::NEG_INFINITY, high: f64::INFINITY };
    if old_median == 0 {
        return Some(unknown);
    }
    let (low, high) = range(old, new, 0.05, change).unwrap_or((unknown.low, unknown.high));
    Some(Comparison { low, high, ..unknown })
}

/// The range of the change of the median, which is outside of it with the chance `outside`. `change` takes the old and
/// the new median. `None` when a side has too few runs.
pub(super) fn range(old: &[u64], new: &[u64], outside: f64, change: fn(u64, u64) -> f64) -> Option<(f64, f64)> {
    if old.len() < FEWEST_RUNS || new.len() < FEWEST_RUNS {
        return None;
    }
    // Sorted, so that the result does not depend on the order of the runs.
    let (mut old, mut new) = (old.to_vec(), new.to_vec());
    old.sort_unstable();
    new.sort_unstable();
    // Percentile bootstrap: Efron and Tibshirani, An Introduction to the Bootstrap, 1993, chapter 13.
    let mut state = SEED;
    let (mut old_drawn, mut new_drawn) = (Vec::with_capacity(old.len()), Vec::with_capacity(new.len()));
    let mut changes = Vec::with_capacity(ROUNDS);
    for _ in 0..ROUNDS {
        resample(&old, &mut old_drawn, &mut state);
        resample(&new, &mut new_drawn, &mut state);
        changes.push(change(median(&mut old_drawn)?, median(&mut new_drawn)?));
    }
    changes.sort_unstable_by(f64::total_cmp);
    let tail = (ROUNDS as f64 * outside / 2.0) as usize;
    let point = change(median(&mut old)?, median(&mut new)?);
    // The range takes in the measured change, so that the two never point in different directions.
    let low = changes.get(tail)?.min(point);
    let high = changes.get(ROUNDS - 1 - tail)?.max(point);
    Some((low, high))
}

/// One or two lines. Says that there is no difference to be seen when zero is in the range.
#[must_use]
pub fn text(comparison: &Comparison) -> String {
    let Comparison { old, new, low, high } = *comparison;
    let medians = format!("measured: {} -> {} cycles", grouped(old.into()), grouped(new.into()));
    if old == 0 {
        return format!("{medians}, no cycles counted for the old build\n");
    }
    if !low.is_finite() || !high.is_finite() {
        return format!("{medians}, too few runs to compare\nRun each build at least {FEWEST_RUNS} times.\n");
    }
    if low <= 0.0 && high >= 0.0 {
        // Adding zero turns -0.0 into 0.0.
        let (low, high) = (low + 0.0, high + 0.0);
        return format!("measured: no difference that can be told from noise ({low:+.1} to {high:+.1} %)\n");
    }
    let (word, near, far) = if high < 0.0 { ("fewer", -high, -low) } else { ("more", low, high) };
    format!("{medians}, {:.1} % {word} ({near:.1} to {far:.1} %)\n", change(old, new).abs())
}

/// With a comma after every third digit from the right.
pub(crate) fn grouped(number: u128) -> String {
    let digits = number.to_string();
    let mut out = String::new();
    for (at, digit) in digits.chars().enumerate() {
        if at > 0 && (digits.len() - at).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// In percent of `old`, which counts as 1 when it is 0.
fn change(old: u64, new: u64) -> f64 {
    let old = old.max(1) as f64;
    (new as f64 - old) / old * 100.0
}

/// Reorders the values.
pub(super) fn median(values: &mut [u64]) -> Option<u64> {
    let middle = values.len() / 2;
    if middle >= values.len() {
        return None;
    }
    let even = values.len().is_multiple_of(2);
    let (below, &mut upper, _) = values.select_nth_unstable(middle);
    let lower = match below.iter().max() {
        Some(&lower) if even => lower,
        _ => upper,
    };
    Some(lower + (upper - lower) / 2)
}

/// As many values as there are, each drawn from all of them.
fn resample(from: &[u64], into: &mut Vec<u64>, state: &mut u64) {
    into.clear();
    for _ in 0..from.len() {
        // The high half of the product is below the length.
        let at = ((u128::from(random(state)) * from.len() as u128) >> 64) as usize;
        into.extend(from.get(at));
    }
}

/// SplitMix64: Steele, Lea and Flood, Fast splittable pseudorandom number generators, OOPSLA 2014.
fn random(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_side_without_runs_gives_nothing() {
        assert_eq!(compare(&[], &[1]), None);
        assert_eq!(compare(&[1], &[]), None);
    }

    #[test]
    fn asks_for_more_runs_below_five() {
        let comparison = compare(&[1000, 1002, 998, 1001], &[900; 5]).unwrap();
        assert_eq!((comparison.old, comparison.new), (1000, 900));
        assert_eq!((comparison.low, comparison.high), (f64::NEG_INFINITY, f64::INFINITY));
        assert_eq!(
            text(&comparison),
            "measured: 1,000 -> 900 cycles, too few runs to compare\nRun each build at least 5 times.\n"
        );
    }

    #[test]
    fn says_how_many_fewer_or_more() {
        let fewer = compare(&[1000; 5], &[900; 5]).unwrap();
        assert_eq!((fewer.low, fewer.high), (-10.0, -10.0));
        assert_eq!(text(&fewer), "measured: 1,000 -> 900 cycles, 10.0 % fewer (10.0 to 10.0 %)\n");
        let more = compare(&[2_000_000; 7], &[2_500_000; 7]).unwrap();
        assert_eq!(text(&more), "measured: 2,000,000 -> 2,500,000 cycles, 25.0 % more (25.0 to 25.0 %)\n");
    }

    #[test]
    fn noise_is_no_difference() {
        let old = [100, 110, 90, 105, 95, 102, 98];
        let new = [101, 109, 91, 104, 96, 99, 103];
        let comparison = compare(&old, &new).unwrap();
        assert!(comparison.low < 0.0 && comparison.high > 0.0, "{comparison:?}");
        assert!(text(&comparison).starts_with("measured: no difference that can be told from noise (-"));
        let same = compare(&[100; 5], &[100; 5]).unwrap();
        assert_eq!(text(&same), "measured: no difference that can be told from noise (+0.0 to +0.0 %)\n");
    }

    #[test]
    fn the_order_of_the_runs_does_not_matter() {
        assert_eq!(compare(&[5, 9, 7, 6, 8], &[4, 1, 3, 5, 2]), compare(&[9, 8, 7, 6, 5], &[1, 2, 3, 4, 5]));
    }

    #[test]
    fn extreme_values_stay_finite() {
        let comparison = compare(&[u64::MAX; 6], &[u64::MAX - 1; 6]).unwrap();
        assert_eq!((comparison.old, comparison.new), (u64::MAX, u64::MAX - 1));
        assert!(comparison.low.is_finite() && comparison.high.is_finite());
        let zero = compare(&[0; 5], &[7; 5]).unwrap();
        assert_eq!(text(&zero), "measured: 0 -> 7 cycles, no cycles counted for the old build\n");
    }

    #[test]
    fn medians_and_digit_groups() {
        assert_eq!(median(&mut [3, 1, 2]), Some(2));
        assert_eq!(median(&mut [4, 1, 3, 2]), Some(2));
        assert_eq!(median(&mut []), None);
        assert_eq!(grouped(0), "0");
        assert_eq!(grouped(999), "999");
        assert_eq!(grouped(1_204_331), "1,204,331");
    }
}
