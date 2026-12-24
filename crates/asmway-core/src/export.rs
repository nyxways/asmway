//! A build as a tree of files.

use crate::model::{Image, Lines};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextFile {
    /// With `/` between the parts, relative, and safe on Windows.
    pub path: String,
    pub text: String,
}

/// `index.md` first, then one file for each function.
#[must_use]
pub fn export(image: &Image, lines: &Lines) -> Vec<TextFile> {
    let _ = (image, lines);
    Vec::new()
}
