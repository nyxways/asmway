//! Whether one build takes fewer cycles than another.

/// With fewer runs of a side, resampling them shows too little of the noise.
pub(super) const FEWEST_RUNS: usize = 5;
const ROUNDS: usize = 2000;
const SEED: u64 = 0x5EED;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Comparison {
    /// Medians of the runs.
    pub old: u64,
    pub new: u64,
    /// The median of the ratios of the turns, in percent of the old one.
    pub change: f64,
    /// The range that holds the change, with 95 % confidence.
    pub low: f64,
    pub high: f64,
}

/// The i-th run of each side is one turn: the two runs that were made one after the other. `None`: a side has no
/// turns.
///
/// The range is from minus to plus infinity when there are fewer than 5 turns or the old median is 0.
#[must_use]
pub fn compare(old: &[u64], new: &[u64]) -> Option<Comparison> {
    let old_median = median(&mut old.to_vec())?;
    let new_median = median(&mut new.to_vec())?;
    let ratios: Vec<f64> = old.iter().zip(new).map(|(&before, &after)| ratio(before, after)).collect();
    let change = percent(ratio_median(&mut ratios.clone())?);
    let unknown = Comparison { old: old_median, new: new_median, change, low: f64::NEG_INFINITY, high: f64::INFINITY };
    if old_median == 0 {
        return Some(unknown);
    }
    let (low, high) = turn_range(&ratios, 0.05).unwrap_or((unknown.low, unknown.high));
    Some(Comparison { low, high, ..unknown })
}

/// The new cycles of a turn in relation to its old ones, which counts an old of 0 as 1. Both runs of a turn come from
/// the same stretch of the machine, so a slowdown that hits both cancels out in the ratio.
fn ratio(old: u64, new: u64) -> f64 {
    new as f64 / old.max(1) as f64
}

/// In percent of the old one.
fn percent(value: f64) -> f64 {
    (value - 1.0) * 100.0
}

/// The middle ratio, or the mean of the two middle ones. Reorders the values.
///
/// The median and not the mean, so that one turn that another program disturbed does not move it. Hodges-Lehmann on
/// the log ratios is more efficient, but takes n² averages in each of the resampled rounds.
fn ratio_median(values: &mut [f64]) -> Option<f64> {
    values.sort_unstable_by(f64::total_cmp);
    let count = values.len();
    let upper = *values.get(count / 2)?;
    if !count.is_multiple_of(2) {
        return Some(upper);
    }
    Some((*values.get(count / 2 - 1)? + upper) / 2.0)
}

/// The range of the change of the median ratio, in percent, which is outside of it with the chance `outside`. The turns
/// are resampled whole: the two runs of a turn stay together, so a drift that slows both of them moves neither ratio.
/// `None` when there are too few turns.
fn turn_range(ratios: &[f64], outside: f64) -> Option<(f64, f64)> {
    if ratios.len() < FEWEST_RUNS {
        return None;
    }
    // Sorted, so that the result does not depend on the order of the turns.
    let mut sorted = ratios.to_vec();
    sorted.sort_unstable_by(f64::total_cmp);
    // Percentile bootstrap, as in `range`.
    let mut state = SEED;
    let mut drawn = Vec::with_capacity(sorted.len());
    let mut changes = Vec::with_capacity(ROUNDS);
    for _ in 0..ROUNDS {
        resample(sorted.as_slice(), &mut drawn, &mut state);
        changes.push(percent(ratio_median(&mut drawn)?));
    }
    changes.sort_unstable_by(f64::total_cmp);
    let tail = (ROUNDS as f64 * outside / 2.0) as usize;
    let point = percent(ratio_median(&mut sorted)?);
    // The range takes in the measured change, so that the two never point in different directions.
    let low = changes.get(tail)?.min(point);
    let high = changes.get(ROUNDS - 1 - tail)?.max(point);
    Some((low, high))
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
    let Comparison { old, new, change, low, high } = *comparison;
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
    format!("{medians}, {:.1} % {word} ({near:.1} to {far:.1} %)\n", change.abs())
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
fn resample<T: Copy>(from: &[T], into: &mut Vec<T>, state: &mut u64) {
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
        assert!((fewer.low + 10.0).abs() < 1e-9 && (fewer.high + 10.0).abs() < 1e-9, "{fewer:?}");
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
    }

    #[test]
    fn a_program_compared_with_itself_has_no_difference() {
        let runs = [1_000, 1_030, 990, 1_010, 1_005, 995, 1_020];
        let comparison = compare(&runs, &runs).unwrap();
        assert_eq!(text(&comparison), "measured: no difference that can be told from noise (+0.0 to +0.0 %)\n");
    }

    #[test]
    fn a_drift_that_slows_both_runs_of_each_turn_does_not_hide_a_change() {
        // The machine gets 2 % busier from turn to turn. In each turn the new build takes 97 % of the old one's
        // cycles, with 0.5 % of noise that goes one way and then the other. The ratios are 0.96515 and 0.97485.
        let old: Vec<u64> = (0..20u64).map(|turn| 10_000 * (100 + 2 * turn)).collect();
        let new: Vec<u64> = old
            .iter()
            .enumerate()
            .map(|(turn, &cycles)| {
                let noise = if turn % 2 == 0 { 1005 } else { 995 };
                cycles * 97 * noise / 100_000
            })
            .collect();
        let comparison = compare(&old, &new).unwrap();
        assert!((comparison.change + 3.0).abs() < 0.1, "{comparison:?}");
        // Ten turns of each ratio: a resampled median is -3.485 %, -3.0 % or -2.515 %, so the range is about -3.5 to -2.5.
        assert!(comparison.low > -4.0 && comparison.high < -2.0, "{comparison:?}");
        assert!(text(&comparison).contains(", 3.0 % fewer ("), "{}", text(&comparison));
        // The medians of the two sides alone do not show it.
        let medians = |old: u64, new: u64| percent(ratio(old, new));
        let (low, high) = range(&old, &new, 0.05, medians).unwrap();
        assert!(low < 0.0 && high > 0.0, "{low} to {high}");
    }

    #[test]
    fn the_order_of_the_turns_does_not_matter() {
        assert_eq!(compare(&[5, 9, 7, 6, 8], &[4, 1, 3, 5, 2]), compare(&[9, 8, 7, 6, 5], &[1, 2, 3, 5, 4]));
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
