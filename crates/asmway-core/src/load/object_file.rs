//! Object files before linking: COFF `.obj` and ELF `.o`.

use super::LoadError;
use crate::model::Image;

pub(super) fn load(file: &[u8]) -> Result<Image, LoadError> {
    let _ = file;
    Err(LoadError::Format)
}
