use std::collections::BTreeMap;
use std::fmt::Write as _;

use crate::model::{Flow, Function, FunctionPair, Image, Mem, PairedBy};
use crate::{isa, names};

/// Shorter functions are alike by chance.
const MIN_INSNS: usize = 6;

/// Every function of both sides once: pairs in the order of `new`, then those only in `new`, then those only in `old`.
#[must_use]
pub fn functions(old: &Image, new: &Image) -> Vec<FunctionPair> {
    // For each function of `new`, its partner in `old`.
    let mut partners: Vec<Option<(usize, PairedBy)>> = vec![None; new.functions.len()];
    let mut taken = vec![false; old.functions.len()];
    let old_names = group(old.functions.iter().enumerate(), name_key);
    for (key, news) in group(new.functions.iter().enumerate(), name_key) {
        for (&o, &n) in old_names.get(&key).into_iter().flatten().zip(&news) {
            set(&mut partners, &mut taken, (o, n), PairedBy::Name);
        }
    }

    let old_left = old.functions.iter().enumerate().filter(|&(o, _)| taken.get(o) == Some(&false));
    let new_left = new.functions.iter().enumerate().filter(|&(n, _)| partners.get(n) == Some(&None));
    // Both maps are built before any pair is added, so what was unique stays so.
    let new_code = group(new_left, |f| code_key(new, f));
    let old_code = group(old_left, |f| code_key(old, f));
    for (code, news) in new_code {
        if let ([n], Some([o])) = (news.as_slice(), old_code.get(&code).map(Vec::as_slice)) {
            set(&mut partners, &mut taken, (*o, *n), PairedBy::Code);
        }
    }

    let paired = partners
        .iter()
        .enumerate()
        .filter_map(|(n, p)| p.map(|(o, by)| FunctionPair { old: Some(o), new: Some(n), by }));
    let added = partners.iter().enumerate().filter(|(_, p)| p.is_none()).map(|(n, _)| FunctionPair {
        old: None,
        new: Some(n),
        by: PairedBy::Nothing,
    });
    let gone = taken.iter().enumerate().filter(|(_, taken)| !**taken).map(|(o, _)| FunctionPair {
        old: Some(o),
        new: None,
        by: PairedBy::Nothing,
    });
    paired.chain(added).chain(gone).collect()
}

fn set(partners: &mut [Option<(usize, PairedBy)>], taken: &mut [bool], (o, n): (usize, usize), by: PairedBy) {
    if let (Some(taken), Some(partner)) = (taken.get_mut(o), partners.get_mut(n)) {
        *taken = true;
        *partner = Some((o, by));
    }
}

/// The functions that have a key, by key, each list in address order.
fn group<'a>(
    functions: impl Iterator<Item = (usize, &'a Function)>,
    key: impl Fn(&Function) -> Option<String>,
) -> BTreeMap<String, Vec<usize>> {
    let mut groups: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (at, function) in functions {
        if let Some(key) = key(function) {
            groups.entry(key).or_default().push(at);
        }
    }
    groups
}

fn name_key(function: &Function) -> Option<String> {
    function.name.as_deref().map(names::key)
}

/// The instructions without what moves when code or data moves: addresses and branch targets.
fn code_key(image: &Image, function: &Function) -> Option<String> {
    let insns = isa::decode(image, function);
    if insns.len() < MIN_INSNS {
        return None;
    }
    let mut key = String::new();
    for insn in insns {
        let mut facts = insn.facts;
        facts.mem = facts.mem.map(|m| if m.base.is_none() { Mem { disp: 0, ..m } } else { m });
        let flow = match insn.flow {
            Flow::Next => "next",
            Flow::Jump(_) => "jump",
            Flow::Branch(_) => "branch",
            Flow::Switch(_) => "switch",
            Flow::TailCall(_) => "tail call",
            Flow::TailBranch(_) => "tail branch",
            Flow::Call(_) => "call",
            Flow::LastCall(_) => "last call",
            Flow::Return => "return",
            Flow::Stop => "stop",
        };
        // Writing to a String cannot fail.
        let _ = write!(key, "{} {flow} {facts:?};", insn.len);
    }
    Some(key)
}

#[cfg(test)]
mod tests {
    use iced_x86::code_asm::*;

    use super::*;
    use crate::model::Segment;

    /// Six instructions, or five when `short`; `callee` moves only a displacement.
    fn body(at: u64, callee: u64, short: bool) -> Vec<u8> {
        let mut a = CodeAssembler::new(64).unwrap();
        a.mov(eax, ecx).unwrap();
        a.add(eax, edx).unwrap();
        a.call(callee).unwrap();
        a.xor(eax, edx).unwrap();
        if !short {
            a.sub(eax, ecx).unwrap();
        }
        a.ret().unwrap();
        a.assemble(at).unwrap()
    }

    /// One function every 0x100 bytes.
    fn image(functions: &[(Option<&str>, u64, bool)]) -> Image {
        let mut image = Image::default();
        for (at, &(name, callee, short)) in (0x1000u64..).step_by(0x100).zip(functions) {
            let bytes = body(at, callee, short);
            image.functions.push(Function { address: at, size: bytes.len() as u64, name: name.map(str::to_owned) });
            image.segments.push(Segment { address: at, bytes, executable: true, writable: false });
        }
        image
    }

    fn pair(old: Option<usize>, new: Option<usize>, by: PairedBy) -> FunctionPair {
        FunctionPair { old, new, by }
    }

    #[test]
    fn pairs_by_name_in_address_order() {
        let old = image(&[(Some("a"), 0x5000, true), (Some("f"), 0x5000, true), (Some("f"), 0x5000, true)]);
        let new = image(&[(Some("f"), 0x5000, true), (Some("a.cold"), 0x5000, true)]);
        assert_eq!(
            functions(&old, &new),
            [
                pair(Some(1), Some(0), PairedBy::Name),
                pair(Some(0), Some(1), PairedBy::Name),
                pair(Some(2), None, PairedBy::Nothing),
            ]
        );
    }

    #[test]
    fn pairs_equal_code_under_other_names() {
        let old = image(&[(Some("before"), 0x5000, false)]);
        let new = image(&[(None, 0x6000, false)]);
        assert_eq!(functions(&old, &new), [pair(Some(0), Some(0), PairedBy::Code)]);
    }

    #[test]
    fn does_not_pair_small_or_ambiguous_code() {
        let apart = |old: &Image, new: &Image| functions(old, new).iter().all(|p| p.by == PairedBy::Nothing);
        assert!(apart(&image(&[(Some("a"), 0x5000, true)]), &image(&[(Some("b"), 0x5000, true)])));
        let two = image(&[(Some("a"), 0x5000, false), (Some("b"), 0x5000, false)]);
        assert!(apart(&two, &image(&[(Some("c"), 0x5000, false)])));
    }

    #[test]
    fn lists_new_before_gone() {
        let old = image(&[(Some("a"), 0x5000, true)]);
        let new = image(&[(Some("b"), 0x5000, true)]);
        assert_eq!(
            functions(&old, &new),
            [pair(None, Some(0), PairedBy::Nothing), pair(Some(0), None, PairedBy::Nothing)]
        );
        assert!(functions(&Image::default(), &Image::default()).is_empty());
    }
}
