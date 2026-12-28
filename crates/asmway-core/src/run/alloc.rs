//! What a run of bytecode allocated, from samples that the runtime took of its allocations.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use crate::model::{Image, Lines};
use crate::run::cycles::grouped;
use crate::run::profile::{function_of, percent, shown};

/// One sample.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Allocation {
    /// The instruction of the build that the allocation came from, the nearest one of its calls.
    pub at: Option<u64>,
    /// The name of the type.
    pub kind: String,
    /// The bytes that the sample stands for.
    pub bytes: u64,
}

/// Lines that are shown below one function.
const PLACES: usize = 8;

fn bytes_of(bytes: u128) -> String {
    let tenths = bytes.saturating_mul(10) >> 20;
    format!("{}.{} MB", grouped(tenths / 10), tenths % 10)
}

fn line(lines: &Lines, address: u64) -> Option<String> {
    let frame = lines.at(address).first()?;
    let file = lines.files.get(frame.file?)?;
    let name = file.rsplit(['/', '\\']).next().unwrap_or(file);
    (frame.line > 0).then(|| format!("{name}:{}", frame.line))
}

/// The bytes of each type at each line.
type Places = BTreeMap<(String, Option<String>), u128>;

/// The functions of the build by what they allocated, each with its types and lines. At most `limit` functions.
#[must_use]
pub fn text(image: &Image, lines: &Lines, allocations: &[Allocation], limit: usize) -> String {
    let total: u128 = allocations.iter().map(|one| u128::from(one.bytes)).sum();
    let count = grouped(allocations.len() as u128);
    let mut out = format!("allocated: about {}, estimated from {count} samples\n", bytes_of(total));
    let mut functions: BTreeMap<String, (u128, Places)> = BTreeMap::new();
    for one in allocations {
        let function = one.at.and_then(|at| function_of(image, at)).and_then(|at| image.functions.get(at));
        let name = function
            .map_or_else(|| "(no method of the build in the stack)".to_owned(), |function| shown(image, function));
        let (sum, places) = functions.entry(name).or_default();
        let bytes = u128::from(one.bytes);
        *sum += bytes;
        *places.entry((one.kind.clone(), one.at.and_then(|at| line(lines, at)))).or_default() += bytes;
    }
    let mut functions: Vec<_> = functions.into_iter().collect();
    functions.sort_by(|one, other| other.1.0.cmp(&one.1.0).then_with(|| one.0.cmp(&other.0)));
    // Less than this would be shown as none.
    let enough = |bytes: u128| bytes.saturating_mul(1000) >= total;
    for (name, (sum, places)) in functions.iter().filter(|(_, (sum, _))| enough(*sum)).take(limit) {
        let _ = writeln!(out, "{}  {name}", percent(*sum, total));
        let mut places: Vec<_> = places.iter().collect();
        places.sort_by(|one, other| other.1.cmp(one.1).then_with(|| one.0.cmp(other.0)));
        for ((kind, line), bytes) in places.into_iter().filter(|(_, bytes)| enough(**bytes)).take(PLACES) {
            let line = line.as_ref().map(|line| format!("  {line}")).unwrap_or_default();
            let _ = writeln!(out, "  {}  {kind}{line}", percent(*bytes, total));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Function, Segment};

    #[test]
    fn by_function_and_type() {
        let segment = Segment { address: 0x1000, bytes: vec![0; 16], executable: true, writable: false };
        let function = Function { address: 0x1000, size: 16, name: Some("A.f()".to_owned()) };
        let image = Image { segments: vec![segment], functions: vec![function], ..Image::default() };
        let one = |at, kind: &str, mb: u64| Allocation { at, kind: kind.to_owned(), bytes: mb << 20 };
        let all = [one(Some(0x1004), "int[]", 1), one(Some(0x1004), "int[]", 2), one(None, "B", 1)];
        assert_eq!(
            text(&image, &Lines::default(), &all, 5),
            "allocated: about 4.0 MB, estimated from 3 samples\n 75.0 %  A.f()\n   75.0 %  int[]\n \
             25.0 %  (no method of the build in the stack)\n   25.0 %  B\n"
        );
    }
}
