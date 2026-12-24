//! Samples put on functions and loops.

use std::collections::BTreeMap;

use crate::model::Image;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Samples {
    /// How often a thread was found at an address of the image.
    pub at: BTreeMap<u64, u64>,
    /// Samples in other modules, by the file name of the module.
    pub elsewhere: BTreeMap<String, u64>,
}

/// The functions by their share of the samples, each with its loops, as text. At most `limit` functions.
#[must_use]
pub fn text(image: &Image, samples: &Samples, limit: usize) -> String {
    let _ = (image, samples, limit);
    String::new()
}

/// The share of all samples, from 0 to 1, that are in the functions whose display name contains `name`.
#[must_use]
pub fn share(image: &Image, samples: &Samples, name: &str) -> f64 {
    let _ = (image, samples, name);
    0.0
}
