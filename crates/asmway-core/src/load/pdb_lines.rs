//! Source lines and inlined functions from a PDB.

use super::LoadError;
use crate::model::Lines;

/// `base` is the image base. That the PDB belongs to the image is checked by `pdb::functions` already.
pub(super) fn lines(debug: &[u8], base: u64) -> Result<Lines, LoadError> {
    let _ = (debug, base);
    Ok(Lines::default())
}
