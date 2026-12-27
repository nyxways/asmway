//! Samples put on functions and loops.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::time::Duration;

use crate::model::{Body, Function, Image, Lines};
use crate::reasons::{innermost_user, located};
use crate::run::calls::{Caller, NO_FUNCTION, Time, Times};
use crate::run::cycles::grouped;
use crate::{describe, diff, names};

/// With fewer samples, a difference between two shares is mostly chance.
pub(crate) const FEW: u128 = 100;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Samples {
    /// How often a thread was found at an address of the image.
    pub at: BTreeMap<u64, u64>,
    /// Samples in other modules, by the file name of the module.
    pub elsewhere: BTreeMap<String, u64>,
}

impl Samples {
    /// Adds those of another run.
    pub fn add(&mut self, other: &Self) {
        for (&address, &count) in &other.at {
            *self.at.entry(address).or_default() += count;
        }
        for (module, &count) in &other.elsewhere {
            *self.elsewhere.entry(module.clone()).or_default() += count;
        }
    }
}

/// The samples of one function, or of the addresses that are in none.
#[derive(Default)]
struct Hits {
    count: u128,
    at: Vec<(u64, u64)>,
}

/// What stands beside the names of a list.
pub(super) trait Columns {
    fn function(&self, count: u128, name: &str) -> String;
    /// Of a loop or another module.
    fn part(&self, count: u128) -> String;
    /// Lines below a function or another module.
    fn notes(&self, _out: &mut String, _name: &str, _module: bool) {}
}

/// The most callers that are shown of one function.
const CALLERS: usize = 3;
/// A caller is shown from this share of the time of the function on, in percent.
const CALLER_SHARE: u64 = 10;
/// The most functions that are shown of another module.
const ENTERED: usize = 5;

struct Shares<'a> {
    total: u128,
    times: &'a Times,
}

impl Columns for Shares<'_> {
    fn function(&self, count: u128, name: &str) -> String {
        let all = self.times.functions.get(name).map_or(count, |time| time.total.into());
        format!("{}  {}", percent(count, self.total), percent(all, self.total))
    }

    fn part(&self, count: u128) -> String {
        percent(count, self.total)
    }

    fn notes(&self, out: &mut String, name: &str, module: bool) {
        let list = if module { &self.times.modules } else { &self.times.functions };
        for line in list.get(name).map(callers).unwrap_or_default() {
            let _ = writeln!(out, "    {line}");
        }
        let Some(entered) = self.times.entered.get(name).filter(|_| module) else { return };
        let mut entered: Vec<_> = entered.iter().map(|(name, count)| (name, u128::from(*count))).collect();
        entered.retain(|(_, count)| count.saturating_mul(100) >= self.total);
        entered.sort_by_key(|(name, count)| (Reverse(*count), *name));
        for (name, count) in entered.into_iter().take(ENTERED) {
            let _ = writeln!(out, "  {}  {name}", self.part(count));
        }
    }
}

fn callers(time: &Time) -> Vec<String> {
    let mut callers: Vec<(&Caller, u64)> = time.callers.iter().map(|(caller, count)| (caller, *count)).collect();
    callers.sort_by_key(|(_, count)| Reverse(*count));
    callers.retain(|(_, count)| count.saturating_mul(100) >= time.total.saturating_mul(CALLER_SHARE));
    let line = |(caller, count): (&Caller, u64)| {
        let share = (count.saturating_mul(200) + time.total) / time.total.saturating_mul(2).max(1);
        let name = caller.name.as_deref().unwrap_or("an unknown function");
        let through = caller.through.as_ref().map(|name| format!(", through {name}")).unwrap_or_default();
        format!("{share} % of it called from {name}{through}")
    };
    callers.into_iter().take(CALLERS).map(line).collect()
}

/// How much was measured: the first lines of a text.
#[must_use]
pub fn measured(samples: &Samples, time: Duration) -> String {
    let total = total(samples);
    let s = if total == 1 { "" } else { "s" };
    let few = if total < FEW { "Too few samples to compare.\n" } else { "" };
    format!("measured: {} sample{s}, {} ms of processor time\n{few}", grouped(total), grouped(time.as_millis()))
}

/// The functions by their share of the samples, each with its loops and who called it, then the functions that take
/// time in what they call, as text. At most `limit` functions in each list.
#[must_use]
pub fn text(image: &Image, lines: &Lines, samples: &Samples, times: &Times, time: Duration, limit: usize) -> String {
    let total = total(samples);
    let mut out = measured(samples, time);
    if times.cut.saturating_mul(100) >= times.samples && times.cut > 0 {
        let share = percent(times.cut.into(), times.samples.into());
        let _ = writeln!(out, "The calls of {} of the samples are known in part only.", share.trim_start());
    }
    if total > 0 {
        out.push_str("   self    total\n");
    }
    let shown = listing(&mut out, image, lines, samples, limit, &Shares { total, times });

    let mut around: Vec<(&String, &Time)> = times
        .functions
        .iter()
        .filter(|(name, time)| time.users && time.total > time.own && !shown.contains(*name) && *name != NO_FUNCTION)
        .filter(|(_, time)| u128::from(time.total).saturating_mul(100) >= total)
        .collect();
    around.sort_by_key(|(name, time)| (Reverse(time.total), *name));
    if !around.is_empty() {
        out.push_str("With what they call:\n");
    }
    for (name, time) in around.into_iter().take(limit) {
        let _ = writeln!(out, "{}  {name}", percent(time.total.into(), total));
    }
    out
}

/// The functions, their loops and the other modules. Gives the names of the functions.
pub(super) fn listing(
    out: &mut String,
    image: &Image,
    lines: &Lines,
    samples: &Samples,
    limit: usize,
    columns: &dyn Columns,
) -> BTreeSet<String> {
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

    let mut names = BTreeSet::new();
    for (index, hits) in functions.into_iter().take(limit) {
        let function = index.and_then(|i| image.functions.get(i));
        let name = function.map_or_else(|| NO_FUNCTION.to_owned(), |function| shown(image, function));
        let _ = writeln!(out, "{}  {name}", columns.function(hits.count, &name));
        columns.notes(out, &name, false);
        if let Some(function) = function {
            loops(out, image, lines, &diff::body(image, function), &hits.at, total, columns);
        }
        names.insert(name);
    }
    if !modules.is_empty() {
        out.push_str("Other modules:\n");
        for (name, count) in modules {
            let _ = writeln!(out, "{}  {name}", columns.part(u128::from(*count)));
            columns.notes(out, name, true);
        }
    }
    names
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
pub(super) fn function_of(image: &Image, address: u64) -> Option<usize> {
    let index = image.functions.partition_point(|f| f.address <= address).checked_sub(1)?;
    let start = image.functions.get(index)?.address;
    // Padding does not reach into another segment.
    let segment = image.segments.partition_point(|s| s.address <= start).checked_sub(1)?;
    let segment = image.segments.get(segment)?;
    let offset = usize::try_from(address.checked_sub(segment.address)?).ok()?;
    (offset < segment.bytes.len()).then_some(index)
}

/// Also the name of its time in `Times`.
pub(super) fn shown(image: &Image, function: &Function) -> String {
    image.title(function).unwrap_or_else(|| format!("{:#x}", function.address))
}

pub(super) fn percent(count: u128, total: u128) -> String {
    let total = total.max(1);
    let tenths = count.saturating_mul(1000).saturating_add(total / 2) / total;
    format!("{:>3}.{} %", tenths / 10, tenths % 10)
}

/// The loops that hold 1 % of all samples or more, those of inner loops included. The share shown is the loop's own.
fn loops(
    out: &mut String,
    image: &Image,
    lines: &Lines,
    body: &Body,
    at: &[(u64, u64)],
    total: u128,
    columns: &dyn Columns,
) {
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
        let note = image.given.places.get(&header).map(|label| format!("  ; {}", label.text())).unwrap_or_default();
        let indent = depth.saturating_add(1).saturating_mul(2);
        let place = innermost_user(lines, header).map(|line| format!("  {}", located(&line))).unwrap_or_default();
        let _ = writeln!(out, "{:indent$}{}  loop at {header:#x}{place}{colon}{words}{note}", "", columns.part(own));
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::model::{Frame, Ranges, Segment};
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

    /// Without calls.
    fn plain(image: &Image, samples: &Samples, limit: usize) -> String {
        text(image, &Lines::default(), samples, &Times::default(), Duration::from_millis(1234), limit)
    }

    #[test]
    fn callers_and_totals() {
        let image = image();
        let caller = |name: Option<&str>, through: Option<&str>| Caller {
            name: name.map(str::to_owned),
            through: through.map(str::to_owned),
        };
        let callers = |list: &[(Caller, u64)]| list.iter().cloned().collect();
        let time = |own, total, callers| Time { own, total, callers, users: true };
        let times = Times {
            samples: 100,
            cut: 5,
            functions: [
                (
                    "other".to_owned(),
                    time(60, 80, callers(&[(caller(Some("open"), Some("insert")), 64), (caller(None, None), 16)])),
                ),
                ("open".to_owned(), time(0, 64, callers(&[]))),
            ]
            .into(),
            modules: [(
                "a.dll".to_owned(),
                time(40, 40, callers(&[(caller(Some("open"), None), 37), (caller(Some("main"), None), 3)])),
            )]
            .into(),
            entered: [("a.dll".to_owned(), [("Free".to_owned(), 9), ("Alloc".to_owned(), 31)].into())].into(),
        };
        assert_eq!(
            text(
                &image,
                &Lines::default(),
                &samples(&[(0x1010, 60)], &[("a.dll", 40)]),
                &times,
                Duration::from_millis(1234),
                10,
            ),
            "measured: 100 samples, 1,234 ms of processor time\n\
             The calls of 5.0 % of the samples are known in part only.\n   self    total\n 60.0 %   80.0 %  other\n    \
             80 % of it called from open, through insert\n    20 % of it called from an unknown function\n\
             Other modules:\n 40.0 %  a.dll\n    93 % of it called from open\n   31.0 %  Alloc\n    9.0 %  Free\n\
             With what they call:\n 64.0 %  open\n"
        );
    }

    #[test]
    fn functions_loops_and_modules_by_share() {
        let image = image();
        let samples = samples(&[(0x1002, 60), (0x1005, 20), (0x100b, 10), (0x100c, 5)], &[("ntdll.dll", 5)]);
        let shape = describe::shape(diff::body(&image, &image.functions[0]).shapes.first().unwrap());
        let colon = if shape.is_empty() { "" } else { ": " };
        assert_eq!(
            plain(&image, &samples, 10),
            format!(
                "measured: 100 samples, 1,234 ms of processor time\n   self    total\n 95.0 %   95.0 %  kernel\n   80.0 %  loop at 0x1002{colon}{shape}\n\
                 Other modules:\n  5.0 %  ntdll.dll\n"
            )
        );
    }

    #[test]
    fn a_loop_names_its_innermost_line_of_the_user() {
        let image = image();
        let frames = vec![
            Frame { file: Some(0), line: 5, function: Some(0) },
            Frame { file: Some(1), line: 20, function: Some(1) },
        ];
        let lines = Lines {
            ranges: Ranges::of([(0x1002, 0x1005, frames)]),
            files: vec!["C:\\work\\kernel.rs".to_owned(), "C:\\work\\dispatch.rs".to_owned()],
            functions: vec!["inner".to_owned(), "dispatch".to_owned()],
        };
        let out =
            text(&image, &lines, &samples(&[(0x1002, 60)], &[]), &Times::default(), Duration::from_millis(1234), 10);
        assert!(out.contains("loop at 0x1002  kernel.rs:5 in inner"), "{out}");
    }

    #[test]
    fn leaves_out_small_functions_unless_nothing_else_is_there() {
        let image = image();
        let text_of = |s: &Samples| plain(&image, s, 10);
        let small = samples(&[(0x1010, 1)], &[("a.dll", 999)]);
        assert_eq!(
            text_of(&small),
            "measured: 1,000 samples, 1,234 ms of processor time\n   self    total\n  0.1 %    0.1 %  other\nOther modules:\n 99.9 %  a.dll\n"
        );
        let both = samples(&[(0x1010, 500), (0x1009, 1)], &[("a.dll", 499)]);
        assert_eq!(
            text_of(&both),
            "measured: 1,000 samples, 1,234 ms of processor time\n   self    total\n 50.0 %   50.0 %  other\nOther modules:\n 49.9 %  a.dll\n"
        );
    }

    #[test]
    fn few_samples_and_addresses_outside_every_function() {
        let image = image();
        let outside = samples(&[(0x0fff, 1), (0x1011, 1), (u64::MAX, 1)], &[]);
        assert_eq!(
            plain(&image, &outside, 10),
            "measured: 3 samples, 1,234 ms of processor time\nToo few samples to compare.\n   self    total\n100.0 %  100.0 %  (no function)\n"
        );
        assert_eq!(
            plain(&image, &Samples::default(), 10),
            "measured: 0 samples, 1,234 ms of processor time\nToo few samples to compare.\n"
        );
        let huge = samples(&[(0x1010, u64::MAX), (0x1009, u64::MAX)], &[("a.dll", u64::MAX)]);
        assert!(plain(&image, &huge, 1).contains(" 33.3 %   33.3 %  kernel\n"));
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
