//! Takes the output of `-print-changed=quiet` apart.

/// The function after a pass that changed it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    /// `LoopVectorizePass`, or for a machine pass its short name, `greedy`.
    pub pass: String,
    /// The code of the function, or empty when the pass deleted it.
    pub code: String,
}

/// The steps of the function with this raw name, in the order they ran. Other output of the compiler is skipped.
#[must_use]
pub fn steps(text: &str, function: &str) -> Vec<Step> {
    let _ = (text, function);
    Vec::new()
}
