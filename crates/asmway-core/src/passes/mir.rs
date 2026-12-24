//! Machine IR of x86-64.

use super::Measure;

pub(super) fn is_machine(text: &str) -> bool {
    let _ = text;
    false
}

pub(super) fn measure(text: &str) -> Measure {
    let _ = text;
    Measure::default()
}
