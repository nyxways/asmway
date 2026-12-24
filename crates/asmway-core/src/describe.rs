//! A loop in a few words.

use crate::model::Shape;

/// `32-byte vectors, x8, 256 bytes a turn, 1 bounds check`. Only what is out of the ordinary: an empty text for a plain
/// scalar loop.
#[must_use]
pub fn shape(shape: &Shape) -> String {
    let _ = shape;
    String::new()
}
