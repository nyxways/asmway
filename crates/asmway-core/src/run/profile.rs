//! Samples put on functions and loops.

use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::fmt::Write as _;

use crate::model::{Body, Function, Image};
use crate::run::cycles::grouped;
use crate::{describe, diff, names};

/// With fewer samples, a difference between two shares is mostly chance.
pub(super) const FEW: u128 = 100;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Samples {
    /// How often a thread was found at an address of the image.
    pub at: BTreeMap<u64, u64>,
    /// Samples in other modules, by the file name of the module.
    pub elsewhere: BTreeMap<String, u64>,
}

/// The samples of one function, or of the addresses that are in none.
#[derive(Default)]
struct Hits {
    count: u128,
    at: Vec<(u64, u64)>,
}

/// The functions by their share of the samples, each with its loops, as text. At most `limit` functions.
#[must_use]
pub fn text(image: &Image, samples: &Samples, limit: usize) -> String {
    let total = total(samples);
    let s = if total == 1 { "" } else { "s" };
    let mut out = format!("measured: {} sample{s}\n", grouped(total));
    if total < FEW {
        out.push_str("Too few samples to compare.\n");
    }
    listing(&mut out, image, samples, limit, &|count| percent(count, total));
    out
}

/// The functions, their loops and the other modules. `column` writes what stands before each name.
pub(super) fn listing(
    out: &mut String,
    image: &Image,
    samples: &Samples,
    limit: usize,
    column: &dyn Fn(u128) -> String,
) {
    let total = total(samples);
    let counts_enough = |count: u128| count.saturating_mul(100) >= total;

    let mut functions: Vec<_> = by_function(image, samples).into_iter().filter(|(_, hits)| hits.count > 0).collect();
    functions.sort_by_key(|(index, hits)| (Reverse(hits.count), *index));
    let mut modules: Vec<_> = samples.elsewhere.iter().filter(|(_, count)| **count > 0).collect();
    modules.sort_by_key(|(name, count)| (Reverse(**count), *name));
    // Under 1 % is left out, unless that would leave out every function.
    let any_function = functions.iter().any(|(_, hits)| counts_enough(hits.count));
    if any_function {
        functions.retain(|(_, hits)| counts_enough(hits.count));
    }
    let any_module = modules.iter().any(|(_, count)| counts_enough(u128::from(**count)));
    if any_module || !functions.is_empty() {
        modules.retain(|(_, count)| counts_enough(u128::from(**count)));
    }

    for (index, hits) in functions.into_iter().take(limit) {
        let function = index.and_then(|i| image.functions.get(i));
        let name = function.map_or_else(|| "(no function)".to_owned(), shown);
        let _ = writeln!(out, "{}  {name}", column(hits.count));
        if let Some(function) = function {
            loops(out, &diff::body(image, function), &hits.at, total, column);
        }
    }
    if !modules.is_empty() {
        out.push_str("Other modules:\n");
        for (name, count) in modules {
            let _ = writeln!(out, "{}  {name}", column(u128::from(*count)));
        }
    }
}

/// The share of all samples, from 0 to 1, that are in the functions whose display name contains `name`.
#[must_use]
pub fn share(image: &Image, samples: &Samples, name: &str) -> f64 {
    let total = total(samples);
    if total == 0 {
        return 0.0;
    }
    let inside: u128 = by_function(image, samples)
        .into_iter()
        .filter(|(index, _)| {
            let raw = index.and_then(|i| image.functions.get(i)).and_then(|f| f.name.as_deref());
            raw.is_some_and(|raw| names::display(raw).contains(name))
        })
        .fold(0, |sum, (_, hits)| sum.saturating_add(hits.count));
    inside as f64 / total as f64
}

pub(super) fn total(samples: &Samples) -> u128 {
    samples.at.values().chain(samples.elsewhere.values()).fold(0, |sum, &n| sum.saturating_add(u128::from(n)))
}

/// By index into `Image::functions`.
fn by_function(image: &Image, samples: &Samples) -> BTreeMap<Option<usize>, Hits> {
    let mut out: BTreeMap<Option<usize>, Hits> = BTreeMap::new();
    for (&address, &count) in &samples.at {
        let hits = out.entry(function_of(image, address)).or_default();
        hits.count = hits.count.saturating_add(u128::from(count));
        hits.at.push((address, count));
    }
    out
}

/// The last function that starts at or before the address, so that the padding after a function is its own.
fn function_of(image: &Image, address: u64) -> Option<usize> {
    let index = image.functions.partition_point(|f| f.address <= address).checked_sub(1)?;
    let start = image.functions.get(index)?.address;
    // Padding does not reach into another segment.
    let segment = image.segments.partition_point(|s| s.address <= start).checked_sub(1)?;
    let segment = image.segments.get(segment)?;
    let offset = usize::try_from(address.checked_sub(segment.address)?).ok()?;
    (offset < segment.bytes.len()).then_some(index)
}

fn shown(function: &Function) -> String {
    function.name.as_deref().map_or_else(|| format!("{:#x}", function.address), names::display)
}

pub(super) fn percent(count: u128, total: u128) -> String {
    let total = total.max(1);
    let tenths = count.saturating_mul(1000).saturating_add(total / 2) / total;
    format!("{:>3}.{} %", tenths / 10, tenths % 10)
}

/// The loops that hold 1 % of all samples or more, those of inner loops included. The share shown is the loop's own.
fn loops(out: &mut String, body: &Body, at: &[(u64, u64)], total: u128, column: &dyn Fn(u128) -> String) {
    let cfg = &body.cfg;
    // Larger loops first, so that the innermost one is written last.
    let mut by_size: Vec<_> = body.loops.iter().enumerate().collect();
    by_size.sort_by_key(|(_, l)| Reverse(l.blocks.len()));
    let mut innermost = vec![None; cfg.insns.len()];
    for (index, l) in by_size {
        for block in l.blocks.iter().filter_map(|&b| cfg.blocks.get(b)) {
            if let Some(insns) = innermost.get_mut(block.first..block.end) {
                insns.fill(Some(index));
            }
        }
    }

    let mut own = vec![0u128; body.loops.len()];
    for &(address, count) in at {
        let Some(insn) = cfg.insns.partition_point(|i| i.address <= address).checked_sub(1) else { continue };
        if cfg.insns.get(insn).is_none_or(|i| address - i.address >= u64::from(i.len)) {
            continue;
        }
        if let Some(sum) = innermost.get(insn).copied().flatten().and_then(|l| own.get_mut(l)) {
            *sum = sum.saturating_add(u128::from(count));
        }
    }

    let mut inclusive = vec![0u128; body.loops.len()];
    let mut depths = vec![0usize; body.loops.len()];
    for (index, &count) in own.iter().enumerate() {
        // No chain of parents is longer than the list, also when it runs in a circle.
        let parents = std::iter::successors(body.loops.get(index).and_then(|l| l.parent), |&p| {
            body.loops.get(p).and_then(|l| l.parent)
        });
        for (step, around) in std::iter::once(index).chain(parents.take(body.loops.len())).enumerate() {
            if let Some(sum) = inclusive.get_mut(around) {
                *sum = sum.saturating_add(count);
            }
            if let Some(depth) = depths.get_mut(index) {
                *depth = step;
            }
        }
    }

    let mut rows: Vec<_> = body
        .loops
        .iter()
        .zip(&body.shapes)
        .zip(own.iter().zip(&inclusive).zip(&depths))
        .filter(|(_, ((_, inclusive), _))| **inclusive > 0 && inclusive.saturating_mul(100) >= total)
        .filter_map(|((l, shape), ((&own, _), &depth))| {
            let header = cfg.insns_of(l.header).first()?.address;
            Some((header, depth, own, shape))
        })
        .collect();
    rows.sort_by_key(|&(header, depth, ..)| (header, depth));
    for (header, depth, own, shape) in rows {
        let words = describe::shape(shape);
        let colon = if words.is_empty() { "" } else { ": " };
        let indent = depth.saturating_add(1).saturating_mul(2);
        let _ = writeln!(out, "{:indent$}{}  loop at {header:#x}{colon}{words}", "", column(own));
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::model::Segment;
    use iced_x86::code_asm::*;

    /// `kernel` at 0x1000 with a loop at 0x1002 and padding after its end, then `other` at 0x1010.
    pub(in crate::run) fn image() -> Image {
        let mut a = CodeAssembler::new(64).unwrap();
        let mut top = a.create_label();
        a.xor(eax, eax).unwrap();
        a.set_label(&mut top).unwrap();
        a.add(eax, 1).unwrap();
        a.cmp(eax, edi).unwrap();
        a.jne(top).unwrap();
        a.ret().unwrap();
        let mut bytes = a.assemble(0x1000).unwrap();
        bytes.resize(0x10, 0xcc);
        bytes.push(0xc3);
        let function = |address, size, name: &str| Function { address, size, name: Some(name.to_owned()) };
        Image {
            segments: vec![Segment { address: 0x1000, bytes, executable: true, writable: false }],
            functions: vec![function(0x1000, 12, "kernel"), function(0x1010, 1, "other")],
            ..Image::default()
        }
    }

    pub(in crate::run) fn samples(at: &[(u64, u64)], elsewhere: &[(&str, u64)]) -> Samples {
        Samples {
            at: at.iter().copied().collect(),
            elsewhere: elsewhere.iter().map(|&(name, n)| (name.to_owned(), n)).collect(),
        }
    }

    #[test]
    fn functions_loops_and_modules_by_share() {
        let image = image();
        let samples = samples(&[(0x1002, 60), (0x1005, 20), (0x100b, 10), (0x100c, 5)], &[("ntdll.dll", 5)]);
        let shape = describe::shape(diff::body(&image, &image.functions[0]).shapes.first().unwrap());
        let colon = if shape.is_empty() { "" } else { ": " };
        assert_eq!(
            text(&image, &samples, 10),
            format!(
                "measured: 100 samples\n 95.0 %  kernel\n   80.0 %  loop at 0x1002{colon}{shape}\n\
                 Other modules:\n  5.0 %  ntdll.dll\n"
            )
        );
    }

    #[test]
    fn leaves_out_small_functions_unless_nothing_else_is_there() {
        let image = image();
        let text_of = |s: &Samples| text(&image, s, 10);
        let small = samples(&[(0x1010, 1)], &[("a.dll", 999)]);
        assert_eq!(text_of(&small), "measured: 1,000 samples\n  0.1 %  other\nOther modules:\n 99.9 %  a.dll\n");
        let both = samples(&[(0x1010, 500), (0x1009, 1)], &[("a.dll", 499)]);
        assert_eq!(text_of(&both), "measured: 1,000 samples\n 50.0 %  other\nOther modules:\n 49.9 %  a.dll\n");
    }

    #[test]
    fn few_samples_and_addresses_outside_every_function() {
        let image = image();
        let outside = samples(&[(0x0fff, 1), (0x1011, 1), (u64::MAX, 1)], &[]);
        assert_eq!(
            text(&image, &outside, 10),
            "measured: 3 samples\nToo few samples to compare.\n100.0 %  (no function)\n"
        );
        assert_eq!(text(&image, &Samples::default(), 10), "measured: 0 samples\nToo few samples to compare.\n");
        let huge = samples(&[(0x1010, u64::MAX), (0x1009, u64::MAX)], &[("a.dll", u64::MAX)]);
        assert!(text(&image, &huge, 1).contains(" 33.3 %  kernel\n"));
    }

    #[test]
    fn share_of_the_functions_with_a_name() {
        let image = image();
        let samples = samples(&[(0x1002, 1), (0x1010, 2)], &[("kernel.dll", 1)]);
        assert_eq!(share(&image, &samples, "kern"), 0.25);
        assert_eq!(share(&image, &samples, "e"), 0.75);
        assert_eq!(share(&image, &samples, "none"), 0.0);
        assert_eq!(share(&image, &Samples::default(), "kernel"), 0.0);
    }
}
