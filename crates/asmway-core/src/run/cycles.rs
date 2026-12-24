//! Whether one build takes fewer cycles than another.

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
#[must_use]
pub fn compare(old: &[u64], new: &[u64]) -> Option<Comparison> {
    let _ = (old, new);
    None
}

/// One or two lines. Says that there is no difference to be seen when zero is in the range.
#[must_use]
pub fn text(comparison: &Comparison) -> String {
    let _ = comparison;
    String::new()
}
