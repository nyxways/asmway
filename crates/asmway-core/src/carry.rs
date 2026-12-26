//! Takes the names and notes of the user from one build to the next.

use std::collections::HashMap;

use crate::given::{Given, Label, Spot, is_free, spot};
use crate::index::{Index, Source};
use crate::model::{Body, Function, FunctionPair, Image, Lines, LoopFamily, PairedBy};
use crate::{diff, names, pair, parallel};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Carried {
    /// Places of the new build that have no label yet.
    pub found: Vec<(Spot, Label)>,
    pub left: Vec<(Label, Why)>,
}

/// Why a label was not carried.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    Gone,
    /// Several have the name of the function or the variable.
    Several,
    /// The place is inside a function or a variable that is not the same any more.
    Changed,
    /// The user gave the place something else.
    Labelled,
    /// Another place has the name.
    Taken,
}

impl Why {
    #[must_use]
    pub fn text(self) -> &'static str {
        match self {
            Self::Gone => "not in the new build",
            Self::Several => "several have its name",
            Self::Changed => "what it is in changed",
            Self::Labelled => "has another name or note already",
            Self::Taken => "its name is another place already",
        }
    }
}

/// Where the labels of `old` belong in `new`. A wrong name is worse than a lost one, so what is not sure is left.
#[must_use]
pub fn carry(old: (&Image, &Lines), new: (&Image, &Lines)) -> Carried {
    let Given { places, slots, .. } = &old.0.given;
    let places = places.iter().map(|(&address, label)| (address, "", label));
    let slots = slots.iter().map(|((address, slot), label)| (*address, slot.as_str(), label));
    let builds = Builds::new(old, new);
    let index = Index::of_names(vec![Source { name: "", image: new.0, lines: new.1 }]);
    let mut carried = Carried::default();
    for (address, slot, label) in places.chain(slots) {
        let there = builds.place(address, !slot.is_empty()).and_then(|address| {
            let spot = spot(&index, &format!("0x{address:x}{slot}")).map_err(|_| Why::Several)?;
            let given = &new.0.given;
            let has = match &spot.slot {
                Some(slot) => given.slots.get(&(address, slot.clone())),
                None => given.places.get(&address),
            };
            match (has, &label.name) {
                (Some(has), _) if (&has.name, &has.note) == (&label.name, &label.note) => Ok(None),
                (Some(_), _) => Err(Why::Labelled),
                (None, Some(name)) if spot.slot.is_none() && !is_free(&index, &spot, name) => Err(Why::Taken),
                (None, _) => Ok(Some(spot)),
            }
        });
        match there {
            Ok(Some(spot)) => carried.found.push((spot, label.clone())),
            Ok(None) => {}
            Err(why) => carried.left.push((label.clone(), why)),
        }
    }
    carried
}

struct Builds<'a> {
    old: (&'a Image, &'a Lines),
    new: (&'a Image, &'a Lines),
    pairs: Vec<FunctionPair>,
    functions: [Keys; 2],
    variables: [Keys; 2],
}

/// Where each name is, by `names::key`. `None`: at several places.
type Keys = HashMap<String, Option<usize>>;

fn keys<'a>(count: usize, name: impl Fn(usize) -> Option<&'a str> + Sync) -> Keys {
    let mut keys = Keys::new();
    for (at, key) in parallel::map(count, |at| name(at).map(names::key)).into_iter().enumerate() {
        if let Some(key) = key {
            keys.entry(key).and_modify(|only| *only = None).or_insert(Some(at));
        }
    }
    keys
}

impl<'a> Builds<'a> {
    fn new(old: (&'a Image, &'a Lines), new: (&'a Image, &'a Lines)) -> Self {
        let functions =
            |image: &Image| keys(image.functions.len(), |at| image.functions.get(at).and_then(|f| f.name.as_deref()));
        let variables =
            |image: &Image| keys(image.variables.len(), |at| image.variables.get(at).map(|v| v.name.as_str()));
        Self {
            pairs: pair::functions(old.0, new.0),
            functions: [functions(old.0), functions(new.0)],
            variables: [variables(old.0), variables(new.0)],
            old,
            new,
        }
    }

    /// The address in the new build of what is at `address` in the old one. `in_frame`: it is a function, and its stack
    /// frame is what is asked about.
    fn place(&self, address: u64, in_frame: bool) -> Result<u64, Why> {
        let functions = &self.old.0.functions;
        let last = functions.partition_point(|f| f.address <= address).checked_sub(1);
        match last.and_then(|at| Some((at, functions.get(at)?))) {
            Some((at, function)) if address == function.address || address - function.address < function.size => {
                self.in_function(at, function, address, in_frame)
            }
            _ => self.in_variable(address),
        }
    }

    fn in_function(&self, at: usize, function: &Function, address: u64, in_frame: bool) -> Result<u64, Why> {
        let pair = self.pairs.iter().find(|pair| pair.old == Some(at)).ok_or(Why::Gone)?;
        let after = pair.new.and_then(|at| self.new.0.functions.get(at)).ok_or(Why::Gone)?;
        let is_same = pair::same_code((self.old.0, function), (self.new.0, after));
        // Functions of one name are paired in the order of their addresses.
        if pair.by == PairedBy::Name && !is_same {
            let key = function.name.as_deref().map(names::key).unwrap_or_default();
            if self.functions.iter().any(|keys| keys.get(&key) == Some(&None)) {
                return Err(Why::Several);
            }
        }
        if is_same || (address == function.address && !in_frame) {
            return Ok(after.address.wrapping_add(address - function.address));
        }
        if in_frame { None } else { self.of_loop(function, after, address) }.ok_or(Why::Changed)
    }

    /// The start of the loop of `after` that is the one starting at `address` in `before`.
    fn of_loop(&self, before: &Function, after: &Function, address: u64) -> Option<u64> {
        let (a, b) = (diff::body(self.old.0, before), diff::body(self.new.0, after));
        pair::loops(&a, self.old.1, &b, self.new.1).iter().find_map(|group| {
            let ([old], [new]) = (group.old.as_slice(), group.new.as_slice()) else { return None };
            (start(&a, old)? == address).then(|| start(&b, new)).flatten()
        })
    }

    fn in_variable(&self, address: u64) -> Result<u64, Why> {
        let variables = &self.old.0.variables;
        let last = variables.partition_point(|v| v.address <= address).checked_sub(1);
        let before = last.and_then(|at| variables.get(at)).ok_or(Why::Gone)?;
        let offset = address - before.address;
        if offset > 0 && before.size.is_none_or(|size| offset >= size) {
            return Err(Why::Gone);
        }
        let key = names::key(&before.name);
        let [old, new] = &self.variables;
        let at = match (old.get(&key), new.get(&key)) {
            (_, None) => return Err(Why::Gone),
            (Some(Some(_)), Some(Some(at))) => *at,
            _ => return Err(Why::Several),
        };
        let after = self.new.0.variables.get(at).ok_or(Why::Gone)?;
        if offset > 0 && after.size != before.size {
            return Err(Why::Changed);
        }
        Ok(after.address.wrapping_add(offset))
    }
}

fn start(body: &Body, family: &LoopFamily) -> Option<u64> {
    let header = body.loops.get(family.main)?.header;
    Some(body.cfg.insns_of(header).first()?.address)
}

#[cfg(test)]
mod tests {
    use iced_x86::code_asm::*;

    use super::*;
    use crate::given::{Left, apply, build_id};
    use crate::model::{Segment, Variable};

    /// `moved` puts code and data elsewhere, `changed` gives `walk` another instruction before its loop.
    fn build(moved: u64, changed: bool, names: [&str; 3]) -> Image {
        let (code, data) = (0x1000 + moved, 0x9000 + moved * 2);
        let mut image = Image::default();
        for (at, name) in (0_u64..).zip(names) {
            let address = code + at * 0x100;
            let mut a = CodeAssembler::new(64).unwrap();
            if at == 0 {
                let mut again = a.create_label();
                a.xor(eax, eax).unwrap();
                if changed {
                    a.mov(r8, rdx).unwrap();
                }
                a.set_label(&mut again).unwrap();
                a.add(eax, dword_ptr(rdx)).unwrap();
                a.add(rdx, 4).unwrap();
                a.dec(ecx).unwrap();
                a.jne(again).unwrap();
                a.mov(dword_ptr(rsp + 0x18), eax).unwrap();
                a.ret().unwrap();
            } else {
                let mut table = a.create_label();
                a.lea(rcx, ptr(table)).unwrap();
                a.mov(qword_ptr(rsp + 0x20), rcx).unwrap();
                a.add(eax, i32::try_from(at).unwrap()).unwrap();
                a.call(code).unwrap();
                a.imul_2(eax, ecx).unwrap();
                a.ret().unwrap();
                // Another distance in each build.
                (0..data - address - 0x40).step_by(0x100).for_each(|_| a.nop().unwrap());
                a.set_label(&mut table).unwrap();
                a.nop().unwrap();
            }
            let bytes = a.assemble(address).unwrap();
            let size = bytes.iter().position(|&byte| byte == 0xc3).unwrap() as u64 + 1;
            image.functions.push(Function { address, size, name: Some(name.to_owned()).filter(|n| !n.is_empty()) });
            image.segments.push(Segment { address, bytes, executable: true, writable: false });
        }
        image.segments.push(Segment { address: data, bytes: vec![0; 0x100], executable: false, writable: true });
        image.variables = vec![Variable { address: data + moved / 0x10, size: Some(16), name: "count".to_owned() }];
        image
    }

    fn give(image: &mut Image, lines: &str) {
        let text = format!("build {}\n{lines}", build_id(image));
        assert_eq!(apply(image, &text), Left::default());
    }

    /// What was carried as `place name`, and what was left.
    fn carried(old: &Image, new: &Image) -> (Vec<String>, Vec<(String, Why)>) {
        let lines = Lines::default();
        let Carried { found, left } = carry((old, &lines), (new, &lines));
        let found = found.into_iter().map(|(spot, label)| format!("{} {}", spot.text, label.name.unwrap()));
        (found.collect(), left.into_iter().map(|(label, why)| (label.place, why)).collect())
    }

    #[test]
    fn to_code_that_only_moved() {
        let mut old = build(0, false, ["walk", "table", "other"]);
        give(&mut old, "walk  a\ntable@7  b\ntable[rsp+0x20]  c\ncount+0x8  d\n0x9080  e\n");
        let new = build(0x400, false, ["walk", "table", "other"]);
        let (found, left) = carried(&old, &new);
        assert_eq!(found, ["walk a", "table@7 b", "count+0x8 d", "table[rsp+0x20] c"]);
        assert_eq!(left, [("0x9080".to_owned(), Why::Gone)]);
    }

    #[test]
    fn to_code_that_changed_only_what_is_found_again() {
        let mut old = build(0, false, ["walk", "table", "other"]);
        give(&mut old, "walk  a\nwalk@2  turn\nwalk@4  b\nwalk[rsp+0x18]  c\n");
        let new = build(0x400, true, ["walk", "table", "other"]);
        let (found, left) = carried(&old, &new);
        assert_eq!(found, ["walk a", "walk@5 turn"]);
        assert_eq!(left, [("walk@4".to_owned(), Why::Changed), ("walk[rsp+0x18]".to_owned(), Why::Changed)]);
    }

    #[test]
    fn to_functions_without_a_name() {
        let mut old = build(0, false, ["", "table", "table"]);
        give(&mut old, "0x1000  a\n");
        let new = build(0x400, false, ["", "table", "table"]);
        assert_eq!(carried(&old, &new).0, ["0x1400 a"]);
        // Nothing says that it is still the same one.
        let changed = build(0x400, true, ["", "table", "table"]);
        assert_eq!(carried(&old, &changed).1, [("0x1000".to_owned(), Why::Gone)]);
    }

    #[test]
    fn what_the_new_build_says_wins() {
        let mut old = build(0, false, ["walk", "table", "other"]);
        give(&mut old, "walk  a\ntable  b\nother  c\n");
        let mut new = build(0x400, false, ["walk", "table", "other"]);
        give(&mut new, "walk  a\ntable  mine\ncount  c\n");
        let (found, left) = carried(&old, &new);
        assert_eq!(found, Vec::<String>::new());
        assert_eq!(left, [("table".to_owned(), Why::Labelled), ("other".to_owned(), Why::Taken)]);
    }

    #[test]
    fn not_to_one_of_several() {
        let mut old = build(0, false, ["walk", "table", "other"]);
        give(&mut old, "walk  a\n");
        let new = build(0x400, true, ["walk", "walk", "other"]);
        assert_eq!(carried(&old, &new).1, [("walk".to_owned(), Why::Several)]);
    }
}
