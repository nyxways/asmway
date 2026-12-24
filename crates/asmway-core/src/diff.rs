//! The stages in a row.

use crate::model::{Body, Function, FunctionDiff, Image};
use crate::{cfg, find, loops, pair, shape, stack, x86};

#[must_use]
pub fn body(image: &Image, function: &Function) -> Body {
    let cfg = cfg::build(function.address, x86::decode(image, function));
    let loops = loops::find(&cfg);
    let spills = stack::spills(&cfg);
    let (shapes, outside) = shape::shapes(image, &cfg, &loops, &spills);
    Body { cfg, loops, shapes, outside }
}

/// One entry for each function of either side.
#[must_use]
pub fn diff(old: &Image, new: &Image) -> Vec<FunctionDiff> {
    pair::functions(old, new)
        .into_iter()
        .map(|pair| {
            let old_function = pair.old.and_then(|i| old.functions.get(i));
            let new_function = pair.new.and_then(|i| new.functions.get(i));
            let findings = match (old_function, new_function) {
                (Some(o), Some(n)) => {
                    let (o, n) = (body(old, o), body(new, n));
                    find::findings(&o, &n, &pair::loops(&o, &n))
                }
                _ => Vec::new(),
            };
            FunctionDiff {
                pair,
                old_name: old_function.and_then(|f| f.name.clone()),
                new_name: new_function.and_then(|f| f.name.clone()),
                findings,
                reasons: Vec::new(),
            }
        })
        .collect()
}
