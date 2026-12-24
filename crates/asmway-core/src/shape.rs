//! What each loop does, and what is done outside the loops.

use crate::model::{Cfg, Image, Loop, Shape, Spills};

/// One shape for each loop, then the one of the instructions in no loop.
#[must_use]
pub fn shapes(image: &Image, cfg: &Cfg, loops: &[Loop], spills: &Spills) -> (Vec<Shape>, Shape) {
    let _ = (image, cfg, spills);
    (vec![Shape::default(); loops.len()], Shape::default())
}
