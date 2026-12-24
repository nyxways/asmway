//! The path that ran, from the registers before each instruction.

use crate::model::{Body, Function, Image};

/// The state of the thread before an instruction runs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Moment {
    /// An address of the image.
    pub address: u64,
    /// By the numbers of `Reg`.
    pub registers: [u64; 16],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Access {
    /// Of the instruction.
    pub at: u64,
    pub address: u64,
    pub size: u16,
    pub write: bool,
}

/// The loads and stores in the order they ran. An instruction that reads and writes gives two, the read first.
/// Moments outside the function are skipped.
#[must_use]
pub fn accesses(body: &Body, moments: &[Moment]) -> Vec<Access> {
    let _ = (body, moments);
    Vec::new()
}

/// How often each loop was entered and turned, and which way each branch went, as text.
#[must_use]
pub fn text(image: &Image, function: &Function, body: &Body, moments: &[Moment]) -> String {
    let _ = (image, function, body, moments);
    String::new()
}
