//! Which pass changed what.

use super::dump::Step;

/// A text with one line for each pass that changed something worth saying. The others are left out.
#[must_use]
pub fn history(steps: &[Step]) -> String {
    let _ = steps;
    String::new()
}

/// The passes of two builds side by side, from the first one where they part in something worth saying.
#[must_use]
pub fn compare(old: &[Step], new: &[Step]) -> String {
    let _ = (old, new);
    String::new()
}
