//! Source lines and inlined functions from the DWARF sections of an ELF file or an object file.

use super::LoadError;
use crate::model::{Image, Lines};

/// `image` is what `load` gives for the same file.
pub(super) fn lines(file: &[u8], image: &Image) -> Result<Lines, LoadError> {
    let _ = (file, image);
    Ok(Lines::default())
}
