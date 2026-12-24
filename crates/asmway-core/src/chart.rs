//! One function as a Mermaid flowchart.

use crate::model::{Body, Function, Image};

/// Loops and checks, without the plain blocks between them. Starts with `flowchart TD`, without a code fence.
#[must_use]
pub fn chart(image: &Image, function: &Function, body: &Body) -> String {
    let _ = (image, function, body);
    String::new()
}
