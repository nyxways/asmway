use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::mem::discriminant;

use crate::index::target;
use crate::model::{Facts, Flow, Function, FunctionPair, Image, Insn, Mem, PairedBy, Sum};
use crate::{isa, names, parallel};

/// Shorter functions are alike by chance.
const MIN_INSNS: usize = 6;

/// Every function of both sides once: pairs in the order of `new`, then those only in `new`, then those only in `old`.
#[must_use]
pub fn functions(old: &Image, new: &Image) -> Vec<FunctionPair> {
    // For each function of `new`, its partner in `old`.
    let mut partners: Vec<Option<(usize, PairedBy)>> = vec![None; new.functions.len()];
    let mut taken = vec![false; old.functions.len()];
    let old_names = group((0..old.functions.len()).collect(), |o| name_key(old.functions.get(o)?));
    for (key, news) in group((0..new.functions.len()).collect(), |n| name_key(new.functions.get(n)?)) {
        for (&o, &n) in old_names.get(&key).into_iter().flatten().zip(&news) {
            set(&mut partners, &mut taken, (o, n), PairedBy::Name);
        }
    }

    let old_left = (0..old.functions.len()).filter(|&o| taken.get(o) == Some(&false)).collect();
    let new_left = (0..new.functions.len()).filter(|&n| partners.get(n) == Some(&None)).collect();
    // Both maps are built before any pair is added, so what was unique stays so.
    let new_code = group(new_left, |n| code_key(new, new.functions.get(n)?));
    let old_code = group(old_left, |o| code_key(old, old.functions.get(o)?));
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
fn group<K: Eq + Hash + Send>(
    functions: Vec<usize>,
    key: impl Fn(usize) -> Option<K> + Sync,
) -> HashMap<K, Vec<usize>> {
    let keys = parallel::map(functions.len(), |at| functions.get(at).and_then(|&function| key(function)));
    let mut groups: HashMap<K, Vec<usize>> = HashMap::new();
    for (function, key) in functions.into_iter().zip(keys) {
        if let Some(key) = key {
            groups.entry(key).or_default().push(function);
        }
    }
    groups
}

fn name_key(function: &Function) -> Option<String> {
    function.name.as_deref().map(names::key)
}

/// Of the instructions without what moves when code or data moves: addresses and branch targets. Two functions with
/// different code have the same key by a chance of one in 2^64.
fn code_key(image: &Image, function: &Function) -> Option<u64> {
    let insns = isa::decode(image, function);
    if insns.len() < MIN_INSNS {
        return None;
    }
    let mut hasher = DefaultHasher::new();
    for insn in insns {
        (insn.len, discriminant(&insn.flow), at_rest(image, function, &insn)).hash(&mut hasher);
    }
    Some(hasher.finish())
}

/// The facts without what moves when code or data moves.
fn at_rest(image: &Image, function: &Function, insn: &Insn) -> Facts {
    let mut facts = insn.facts.clone();
    let is_address = target(image, function, insn).is_some();
    facts.mem = facts.mem.map(|mem| if is_address || mem.base.is_none() { Mem { disp: 0, ..mem } } else { mem });
    facts.sets = facts.sets.map(|sum| if is_address { Sum { disp: 0, ..sum } } else { sum });
    facts
}

/// Whether each instruction is where it was, so that an offset or a stack slot means the same in both. A constant or the
/// target of a call can be another one.
pub(crate) fn same_code((old, before): (&Image, &Function), (new, after): (&Image, &Function)) -> bool {
    let (a, b) = (isa::decode(old, before), isa::decode(new, after));
    let from = |start: &Function, to: u64| to.wrapping_sub(start.address);
    a.len() == b.len()
        && a.iter().zip(&b).all(|(a, b)| {
            let same_flow = match (&a.flow, &b.flow) {
                (Flow::Jump(x), Flow::Jump(y)) | (Flow::Branch(x), Flow::Branch(y)) => {
                    from(before, *x) == from(after, *y)
                }
                (Flow::Switch(x), Flow::Switch(y)) => {
                    x.iter().map(|x| from(before, *x)).eq(y.iter().map(|y| from(after, *y)))
                }
                (x, y) => discriminant(x) == discriminant(y),
            };
            same_flow
                && a.len == b.len
                && from(before, a.address) == from(after, b.address)
                && at_rest(old, before, a) == at_rest(new, after, b)
        })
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
