//! From the bytes of a file to an `Image`.

mod elf;
mod object_file;
mod pdb;
mod pe;

use crate::model::Image;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadError {
    /// Not a format that is read here.
    Format,
    /// Another instruction set than x86-64.
    Machine,
    /// Cut off or wrong inside. What was being read.
    Damaged(&'static str),
    /// The debug file is of another build.
    OtherBuild,
}

/// A function as one source of a file knows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Known {
    pub address: u64,
    pub size: Option<u64>,
    pub name: Option<String>,
}

/// `debug` is the bytes of the PDB that belongs to a PE file.
///
/// # Errors
/// When `file` or `debug` cannot be read.
pub fn load(file: &[u8], debug: Option<&[u8]>) -> Result<Image, LoadError> {
    let _ = (pe::load(file, debug), elf::load(file), object_file::load(file));
    Err(LoadError::Format)
}
