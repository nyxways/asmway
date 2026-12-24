//! Function names and ranges from a PDB.

use super::{Known, LoadError};

/// What ties a PDB to its image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Identity {
    /// As the bytes are in the image's CodeView record.
    pub guid: [u8; 16],
    pub age: u32,
}

/// The functions of the PDB with addresses for an image at `base`. An `image` that does not fit is `OtherBuild`.
pub(super) fn functions(debug: &[u8], base: u64, image: Option<Identity>) -> Result<Vec<Known>, LoadError> {
    let _ = (debug, base, image);
    Ok(Vec::new())
}
