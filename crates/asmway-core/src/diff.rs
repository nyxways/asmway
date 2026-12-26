//! The stages in a row.

use crate::model::{Body, Function, FunctionDiff, Image, Lines};
use crate::{cfg, find, isa, loops, pair, parallel, shape, stack};

#[must_use]
pub fn body(image: &Image, function: &Function) -> Body {
    let cfg = cfg::build(function.address, isa::decode(image, function));
    let loops = loops::find(&cfg);
    let spills = stack::spills(&cfg);
    let (shapes, outside) = shape::shapes(image, &cfg, &loops, &spills);
    Body { cfg, loops, shapes, outside }
}

/// One entry for each function of either side. Without lines, the versions of one source loop are loops of their own.
#[must_use]
pub fn diff((old, old_lines): (&Image, &Lines), (new, new_lines): (&Image, &Lines)) -> Vec<FunctionDiff> {
    let pairs = pair::functions(old, new);
    let findings = parallel::map(pairs.len(), |at| {
        let pair = pairs.get(at)?;
        let (o, n) = (old.functions.get(pair.old?)?, new.functions.get(pair.new?)?);
        let (o, n) = (body(old, o), body(new, n));
        Some(find::findings(&o, &n, &pair::loops(&o, old_lines, &n, new_lines)))
    });
    pairs
        .into_iter()
        .zip(findings)
        .map(|(pair, findings)| {
            let old_function = pair.old.and_then(|i| old.functions.get(i));
            let new_function = pair.new.and_then(|i| new.functions.get(i));
            FunctionDiff {
                pair,
                old_name: old_function.and_then(|f| f.name.clone()),
                new_name: new_function.and_then(|f| f.name.clone()),
                given: None,
                findings: findings.unwrap_or_default(),
                reasons: Vec::new(),
            }
        })
        .collect()
}
