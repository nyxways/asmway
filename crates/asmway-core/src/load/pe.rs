//! PE images: `.exe` and `.dll`.

use super::LoadError;
use crate::model::Image;

pub(super) fn load(file: &[u8], debug: Option<&[u8]>) -> Result<Image, LoadError> {
    let _ = (file, debug.map(|d| super::pdb::functions(d, 0, None)));
    Err(LoadError::Format)
}
