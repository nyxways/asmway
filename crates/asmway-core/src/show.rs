//! One function as nested text.

use crate::model::{Body, Function, Image, Lines};

/// How much is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Detail {
    /// Loops, branches, checks, calls and the values that loops carry.
    Outline,
    /// The instructions too.
    Full,
}

#[must_use]
pub fn show(image: &Image, function: &Function, body: &Body, lines: &Lines, detail: Detail) -> String {
    let _ = (image, function, body, lines, detail);
    String::new()
}

/// Where the values come from that the instruction at `address` reads. `None`: no instruction starts there.
#[must_use]
pub fn why(image: &Image, function: &Function, body: &Body, lines: &Lines, address: u64) -> Option<String> {
    let _ = (image, function, body, lines, address);
    None
}
