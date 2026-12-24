//! Instructions as text.

use std::collections::BTreeMap;

use crate::model::{Function, Image, Insn};

/// One line in Intel syntax, without its address. `labels` names addresses inside the function. Other addresses are
/// given by the display name of what is there, and never as a number that another build would have different.
#[must_use]
pub fn text(image: &Image, function: &Function, insn: &Insn, labels: &BTreeMap<u64, String>) -> String {
    let _ = (image, function, insn, labels);
    String::new()
}
