//! What is made and then not used: variables and fields that are only written, and results that every caller drops.
//!
//! Whatever may be a read counts as one: an address that is taken, code that no path leads to, a name that other files can
//! use.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use super::results::{Fate, Results, Walk};
use super::uses::gaps;
use super::{Index, Kind, Source, UseKind, target};
use crate::model::{Arch, Flow, Function, Image, Insn};
use crate::reasons::named_frames;
use crate::run::shares::Profile;
use crate::types::{TypeId, Types};
use crate::{cfg, fields, isa, parallel};

/// A variable, a field or a function.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub name: String,
    pub address: Option<u64>,
    pub size: Option<u64>,
    /// How many instructions write it, or call it.
    pub count: usize,
    /// Where the first write is, or where the function starts.
    pub source: Option<(String, u32)>,
    /// In code of the user's, or nothing says whose it is.
    pub users: bool,
    /// The samples of a profile in the function.
    pub samples: Option<u128>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Unused {
    pub variables: Vec<Item>,
    pub fields: Vec<Item>,
    pub results: Vec<Item>,
    /// The types are known, without which no field is found.
    pub typed: bool,
    /// The build is bytecode, whose runtime can use things by their names.
    pub runtime: bool,
}

/// Bytes that an instruction uses.
struct Touch {
    address: u64,
    start: u64,
    end: u64,
    /// Never `Update`: one that hands on nothing is a write, and any other a read.
    kind: UseKind,
}

/// The writes of a field, and whether anything else uses it.
#[derive(Default)]
struct Field {
    writes: Vec<u64>,
    read: bool,
    /// In its type.
    offset: i64,
}

#[derive(Default)]
struct Scan {
    touches: Vec<Touch>,
    results: Results,
    /// Called by code that no path leads to.
    unreached: Vec<u64>,
    fields: BTreeMap<(TypeId, String), Field>,
    /// How far behind a pointer to something that is not known it reads.
    furthest: Option<i64>,
    /// The types of its variables.
    locals: BTreeSet<TypeId>,
    /// The functions that get a pointer, where that is known, and the type that it points to.
    given: BTreeSet<(Option<u64>, TypeId)>,
    /// It only goes on to a function of another file.
    leaves: bool,
}

impl Index<'_> {
    /// Of the first file, whose types these are. None are found in WebAssembly.
    #[must_use]
    pub fn unused(&self, types: &Types, profile: Option<&Profile>) -> Unused {
        let Some(image) = self.files.first().map(|file| file.image) else { return Unused::default() };
        if let Some(wasm) = &image.wasm {
            return super::unused_wasm::unused(self, image, wasm, profile);
        }
        if let Some(bytecode) = &image.bytecode {
            return super::unused_bytecode::unused(self, bytecode, profile);
        }
        let scans = parallel::map(image.functions.len(), |at| {
            image.functions.get(at).map(|function| scan(image, function, types)).unwrap_or_default()
        });
        let held: BTreeSet<u64> = image
            .pointers
            .iter()
            .filter(|&&place| !is_code(image, place))
            .filter_map(|&place| Some(u64::from_le_bytes(*image.read(place, 8)?.first_chunk()?)))
            .collect();
        Unused {
            variables: self.variables(image, &scans, &held),
            fields: self.fields(image, types, &scans),
            results: self.results(image, &scans, &held, profile),
            typed: !types.list.is_empty(),
            runtime: false,
        }
    }

    pub(super) fn is_users(&self, address: u64) -> bool {
        self.files.first().is_none_or(|file| {
            file.lines.ranges.is_empty() || named_frames(file.lines, address).iter().any(|frame| frame.1)
        })
    }

    /// The first of the writes that is in the user's code, or else the first.
    fn write_of(&self, writes: &[u64]) -> (Option<(String, u32)>, bool) {
        let users = writes.iter().find(|&&at| self.is_users(at));
        (users.or(writes.first()).and_then(|&at| self.source_at(0, at)), users.is_some())
    }

    fn variables(&self, image: &Image, scans: &[Scan], held: &BTreeSet<u64>) -> Vec<Item> {
        let mut all: Vec<Field> = image.variables.iter().map(|_| Field::default()).collect();
        let touches = scans.iter().flat_map(|scan| &scan.touches);
        let pointed = held.iter().chain(&image.exported);
        let pointed = pointed.map(|&at| (at, at.saturating_add(1), UseKind::Address, at));
        for (start, end, kind, address) in touches.map(|one| (one.start, one.end, one.kind, one.address)).chain(pointed)
        {
            let first = image.variables.partition_point(|one| one.address <= start).saturating_sub(1);
            for (one, found) in
                image.variables.iter().zip(&mut all).skip(first).take_while(|(one, _)| one.address < end)
            {
                if one.size.is_some_and(|size| one.address.saturating_add(size) <= start) {
                    continue;
                }
                if kind == UseKind::Write {
                    found.writes.push(address);
                } else {
                    found.read = true;
                }
            }
        }
        let mut items: Vec<Item> = image
            .variables
            .iter()
            .zip(&all)
            .filter(|(one, found)| !found.read && !found.writes.is_empty() && !is_code(image, one.address))
            .map(|(one, found)| {
                let (source, users) = self.write_of(&found.writes);
                Item {
                    name: self.place(0, one.address),
                    address: Some(one.address),
                    size: one.size,
                    count: found.writes.len(),
                    source,
                    users,
                    samples: None,
                }
            })
            .collect();
        items.sort_by_key(|item| std::cmp::Reverse(item.count));
        items
    }

    /// Only of types of which something is read by code that knows the type: of the others, nobody sees the reads. And only
    /// where no function that can get to such a type reads that far behind a pointer to something that is not known. What a
    /// function outside of the file gets is read there.
    fn fields(&self, image: &Image, types: &Types, scans: &[Scan]) -> Vec<Item> {
        // A type can be there several times.
        let mut all: HashMap<String, BTreeMap<&str, Field>> = HashMap::new();
        let mut names: HashMap<TypeId, String> = HashMap::new();
        for ((of, name), found) in scans.iter().flat_map(|scan| &scan.fields) {
            let of = names.entry(*of).or_insert_with(|| types.name(Some(*of))).clone();
            let field = all.entry(of).or_default().entry(name).or_default();
            field.writes.extend(&found.writes);
            field.read |= found.read;
            field.offset = found.offset;
        }
        let given = scans.iter().flat_map(|scan| &scan.given).filter(|(to, _)| self.is_outside(image, scans, *to));
        let given = types.behind(given.map(|&(_, of)| of));
        let given: HashSet<String> = given.into_iter().map(|of| types.name(Some(of))).collect();
        let own = self.namespaces();
        let mut items = Vec::new();
        for (of, fields) in &all {
            let some = |read: bool| fields.values().any(|field| field.read == read);
            if of.is_empty() || given.contains(of) || !some(true) || !some(false) {
                continue;
            }
            let leading = types.leading_to(of);
            let furthest = scans.iter().filter(|scan| scan.locals.iter().any(|of| leading.contains(of)));
            let furthest = furthest.filter_map(|scan| scan.furthest).max();
            let is_own = namespace(of).is_none_or(|name| own.is_empty() || own.contains(name));
            let unread = |found: &Field| !found.read && furthest.is_none_or(|furthest| furthest < found.offset);
            for (name, found) in fields.iter().filter(|(_, found)| unread(found)) {
                let (source, users) = self.write_of(&found.writes);
                items.push(Item {
                    name: format!("{of}.{name}"),
                    address: None,
                    size: None,
                    count: found.writes.len(),
                    source,
                    users: users && is_own,
                    samples: None,
                });
            }
        }
        items.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.name.cmp(&b.name)));
        items
    }

    /// Whether nothing says what the function does with a pointer: it is in another file, or without lines.
    fn is_outside(&self, image: &Image, scans: &[Scan], function: Option<u64>) -> bool {
        let Some(address) = function else { return true };
        let at = image.functions.binary_search_by_key(&address, |function| function.address);
        let leaves = at.ok().and_then(|at| scans.get(at)).is_none_or(|scan| scan.leaves);
        let known = |file: &Source<'_>| file.lines.ranges.is_empty() || !named_frames(file.lines, address).is_empty();
        leaves || !self.files.first().is_none_or(known)
    }

    /// The first names of the paths of the user's functions: the crates.
    fn namespaces(&self) -> BTreeSet<&str> {
        let functions = self.symbols.iter().filter(|symbol| symbol.kind == Kind::Function);
        let own = functions.filter(|symbol| symbol.at.first().is_some_and(|at| self.is_users(at.address)));
        own.filter_map(|symbol| namespace(&symbol.name)).collect()
    }

    fn results(&self, image: &Image, scans: &[Scan], held: &BTreeSet<u64>, profile: Option<&Profile>) -> Vec<Item> {
        let functions = &image.functions;
        let number = |address: u64| functions.binary_search_by_key(&address, |function| function.address).ok();
        let mut calls = vec![0_usize; functions.len()];
        let mut needed = vec![[false; 2]; functions.len()];
        let addresses = scans.iter().flat_map(|scan| {
            let taken = scan.touches.iter().filter(|touch| touch.kind != UseKind::Write).map(|touch| &touch.start);
            taken.chain(&scan.unreached)
        });
        for at in addresses.chain(held).chain(&image.exported).filter_map(|&address| number(address)) {
            needed.get_mut(at).into_iter().for_each(|one| *one = [true; 2]);
        }
        for (target, fates) in scans.iter().flat_map(|scan| &scan.results.calls) {
            let Some(at) = number(*target) else { continue };
            calls.get_mut(at).into_iter().for_each(|count| *count += 1);
            for (one, fate) in needed.get_mut(at).into_iter().flatten().zip(fates) {
                *one |= *fate == Fate::Used;
            }
        }
        // Nobody knows who calls one without a call.
        for (one, _) in needed.iter_mut().zip(&calls).filter(|(_, count)| **count == 0) {
            *one = [true; 2];
        }
        for kind in 0..2 {
            let is_needed =
                |needed: &[[bool; 2]], at: usize| needed.get(at).and_then(|one| one.get(kind)) == Some(&true);
            let mut work: Vec<usize> = (0..functions.len()).filter(|&at| is_needed(&needed, at)).collect();
            while let Some(results) = work.pop().map(|at| scans.get(at).map(|scan| &scan.results)) {
                // One that returns nothing hands on nothing.
                let Some(results) = results.filter(|results| kind != 0 || !results.nothing) else { continue };
                let passed = results.calls.iter().filter(|(_, fates)| fates.get(kind) == Some(&Fate::Passed));
                for at in passed.filter_map(|(target, _)| number(*target)) {
                    if !is_needed(&needed, at) {
                        needed.get_mut(at).and_then(|one| one.get_mut(kind)).into_iter().for_each(|one| *one = true);
                        work.push(at);
                    }
                }
            }
        }
        let mut items = Vec::new();
        for (((function, scan), needed), count) in functions.iter().zip(scans).zip(needed).zip(calls) {
            let made = scan.results.made;
            if made == [None; 2] || made.iter().zip(needed).any(|(made, needed)| made.is_some() && needed) {
                continue;
            }
            let end = function.address.saturating_add(function.size);
            items.push(Item {
                name: self.place(0, function.address),
                address: Some(function.address),
                size: Some(function.size),
                count,
                source: self.source_at(0, function.address),
                users: self.is_users(function.address),
                samples: profile.and_then(|profile| profile.within(function.address, end)),
            });
        }
        items.sort_by_key(|item| std::cmp::Reverse((item.samples, item.size)));
        items
    }
}

/// `app` of `app::Store`.
fn namespace(name: &str) -> Option<&str> {
    let (first, _) = name.split_once("::")?;
    first.rsplit(['<', '&', ' ']).next()
}

fn is_code(image: &Image, address: u64) -> bool {
    let at = image.segments.partition_point(|segment| segment.address <= address).checked_sub(1);
    at.and_then(|at| image.segments.get(at)).is_none_or(|segment| segment.executable)
}

fn scan(image: &Image, function: &Function, types: &Types) -> Scan {
    if !image.arch.is_native() {
        return Scan::default();
    }
    let cfg = cfg::build(function.address, isa::decode(image, function));
    let walk = Walk::new(image, function, &cfg);
    let mut scan = Scan { results: walk.results(), ..Scan::default() };
    let hands_on = |insn: &Insn| {
        let facts = &insn.facts;
        let at = cfg.insns.partition_point(|one| one.address < insn.address);
        facts.writes.0 != 0 || facts.vectors_written.0 != 0 || walk.flags_are_read(at)
    };
    let kind = |insn: &Insn| match insn.facts.mem {
        Some(mem) if mem.write && (!mem.read || !hands_on(insn)) => UseKind::Write,
        Some(_) => UseKind::Read,
        None => UseKind::Address,
    };
    for insn in &cfg.insns {
        if let Some(start) = target(image, function, insn) {
            let size = insn.facts.mem.map_or(1, |mem| u64::from(mem.size.max(1)));
            let end = start.saturating_add(size);
            scan.touches.push(Touch { address: insn.address, start, end, kind: kind(insn) });
        }
        scan.touches.extend(hidden_addresses(image, insn).map(|start| taken(insn, start)));
    }
    gaps(image, function, &cfg.insns, |insns| {
        for insn in &insns {
            scan.touches.extend(target(image, function, insn).map(|start| taken(insn, start)));
            if let Some(to) = insn.flow.callee() {
                scan.unreached.push(to);
            }
        }
    });
    let places = fields::places(image, function, &cfg, types);
    scan.furthest = places.furthest;
    scan.leaves = matches!(cfg.insns.as_slice(), [insn] if insn.flow == Flow::TailCall(None));
    scan.given = places.given.into_iter().collect();
    scan.locals = types.locals.at(function.address).filter_map(|local| local.of).collect();
    for (insn, of, offset, size) in places.uses {
        let kind = kind(&insn);
        types.touched(of, offset, size, &mut |of, known| {
            let field = scan.fields.entry((of, known.name.clone())).or_default();
            field.offset = i64::try_from(known.offset).unwrap_or(i64::MAX);
            if kind == UseKind::Write {
                field.writes.push(insn.address);
            } else {
                field.read = true;
            }
        });
    }
    scan
}

fn taken(insn: &Insn, start: u64) -> Touch {
    Touch { address: insn.address, start, end: start.saturating_add(1), kind: UseKind::Address }
}

/// Addresses that an instruction of x86-64 can have in it beside the one that it uses: a constant that it stores, and the
/// distance from the start of the file, which compilers for Windows add to that start.
fn hidden_addresses(image: &Image, insn: &Insn) -> impl Iterator<Item = u64> {
    let x86 = image.arch == Arch::X86_64;
    let bytes = image.read(insn.address, usize::from(insn.len)).filter(|_| x86).unwrap_or_default();
    let constant = bytes.last_chunk().map(|bytes| u64::from(u32::from_le_bytes(*bytes)));
    let used = insn.facts.mem.map(|mem| mem.disp.cast_unsigned());
    let constant = constant.filter(|value| used != Some(*value)).filter(|value| {
        image.functions.binary_search_by_key(value, |one| one.address).is_ok()
            || image.variables.binary_search_by_key(value, |one| one.address).is_ok()
    });
    let mem = insn.facts.mem.filter(|mem| mem.base.is_some()).map(|mem| mem.disp);
    let sum = insn.facts.sets.filter(|sum| sum.base.is_some()).map(|sum| sum.disp);
    let distance = mem.or(sum).and_then(|disp| u64::try_from(disp).ok());
    let distance = distance.filter(|&disp| x86 && image.windows && image.base != 0 && disp >= 0x1000);
    constant.into_iter().chain(distance.map(|disp| image.base.saturating_add(disp)))
}

#[cfg(test)]
mod tests {
    use iced_x86::IcedError;
    use iced_x86::code_asm::{CodeAssembler, al, eax, ecx, qword_ptr, r8, rax, rbx, rcx, rdx, rsp, xmm0, xmm1};

    use super::*;
    use crate::index::tests::{Body, DATA, function, image};
    use crate::index::{Source, unused, unused_json};
    use crate::model::{Lines, Variable};
    use crate::types::{Field as Part, Global, Local, Span, Type, TypeKind};

    fn found(image: &Image, types: &Types) -> Unused {
        let lines = Lines::default();
        Index::new(vec![Source { name: "app.exe", image, lines: &lines }]).unused(types, None)
    }

    fn names(items: &[Item]) -> Vec<&str> {
        items.iter().map(|item| item.name.as_str()).collect()
    }

    /// Adds up numbers, which takes a loop.
    fn sum(a: &mut CodeAssembler) -> Result<(), IcedError> {
        let mut top = a.create_label();
        a.xor(eax, eax)?;
        a.set_label(&mut top)?;
        a.add(rax, qword_ptr(rcx))?;
        a.add(rcx, 8)?;
        a.dec(rdx)?;
        a.jne(top)?;
        a.ret()
    }

    /// The results that are not used, where the second function makes one and `main` calls the first.
    fn results(first: Body<'_>, second: Body<'_>) -> Vec<String> {
        let main: Body<'_> = &|a| {
            a.call(function(1))?;
            a.xor(eax, eax)?;
            a.ret()
        };
        let image = image(&[("main", main), ("first", first), ("second", second)]);
        names(&found(&image, &Types::default()).results).into_iter().map(str::to_owned).collect()
    }

    #[test]
    fn a_result_that_every_caller_drops() {
        let drops: Body<'_> = &|a| {
            a.call(function(2))?;
            a.mov(eax, 1)?;
            a.ret()
        };
        assert_eq!(results(drops, &sum), ["second"]);
        // The caller hands it on, and nobody takes it from there.
        let hands_on: Body<'_> = &|a| {
            a.call(function(2))?;
            a.ret()
        };
        assert_eq!(results(hands_on, &sum), ["second"]);
        assert_eq!(results(&|a| a.jmp(function(2)), &sum), ["second"]);
        // One of two calls uses it.
        let uses: Body<'_> = &|a| {
            a.call(function(2))?;
            a.call(function(2))?;
            a.mov(qword_ptr(DATA), rax)?;
            a.ret()
        };
        assert_eq!(results(uses, &sum), [""; 0]);
        // Somebody else can call it through its address.
        let takes: Body<'_> = &|a| {
            a.lea(rcx, qword_ptr(function(2)))?;
            a.mov(qword_ptr(DATA), rcx)?;
            a.call(function(2))?;
            a.mov(eax, 1)?;
            a.ret()
        };
        assert_eq!(results(takes, &sum), [""; 0]);
    }

    #[test]
    fn a_result_that_goes_through_the_stack() {
        let sum: Body<'_> = &|a| {
            a.sub(rsp, 0x18)?;
            a.mov(rax, qword_ptr(rcx))?;
            a.add(rax, qword_ptr(rdx))?;
            a.mov(qword_ptr(rsp + 8), rax)?;
            a.mov(rax, qword_ptr(rsp + 8))?;
            a.add(rsp, 0x18)?;
            a.ret()
        };
        let keeps = |reads: bool| {
            let first = move |a: &mut CodeAssembler| {
                a.sub(rsp, 0x18)?;
                a.call(function(2))?;
                a.mov(qword_ptr(rsp + 8), rax)?;
                a.mov(eax, 1)?;
                if reads {
                    a.mov(rcx, qword_ptr(rsp + 8))?;
                }
                a.add(rsp, 0x18)?;
                a.ret()
            };
            results(&first, sum)
        };
        // A variable that nothing reads.
        assert_eq!(keeps(false), ["second"]);
        assert_eq!(keeps(true), [""; 0]);
        // What goes through is an argument, or is used for more.
        let drops: Body<'_> = &|a| {
            a.call(function(2))?;
            a.mov(eax, 1)?;
            a.ret()
        };
        let argument: Body<'_> = &|a| {
            a.sub(rsp, 0x18)?;
            a.mov(qword_ptr(rsp + 8), rcx)?;
            a.mov(rax, qword_ptr(rsp + 8))?;
            a.add(rsp, 0x18)?;
            a.ret()
        };
        let more: Body<'_> = &|a| {
            a.sub(rsp, 0x18)?;
            a.mov(rax, qword_ptr(rcx))?;
            a.add(rax, qword_ptr(rdx))?;
            a.mov(qword_ptr(rsp + 8), rax)?;
            a.mov(r8, qword_ptr(rsp + 8))?;
            a.mov(rax, qword_ptr(rsp + 8))?;
            a.add(rsp, 0x18)?;
            a.ret()
        };
        assert_eq!(results(drops, sum), ["second"]);
        assert_eq!(results(drops, argument), [""; 0]);
        assert_eq!(results(drops, more), [""; 0]);
    }

    #[test]
    fn a_float_that_nobody_uses() {
        let product: Body<'_> = &|a| {
            a.mulsd(xmm0, xmm1)?;
            a.ret()
        };
        let drops: Body<'_> = &|a| {
            a.call(function(2))?;
            a.xorps(xmm0, xmm0)?;
            a.ret()
        };
        assert_eq!(results(drops, product), ["second"]);
        // The next function can take it.
        let gives: Body<'_> = &|a| {
            a.call(function(2))?;
            a.call(function(0))?;
            a.ret()
        };
        assert_eq!(results(gives, product), [""; 0]);
    }

    #[test]
    fn what_is_no_result() {
        let drops: Body<'_> = &|a| {
            a.call(function(2))?;
            a.mov(eax, 1)?;
            a.ret()
        };
        let none = |second: Body<'_>| assert_eq!(results(drops, second), [""; 0]);
        // What is left of a counter.
        none(&|a| {
            let mut top = a.create_label();
            a.mov(eax, ecx)?;
            a.set_label(&mut top)?;
            a.mov(qword_ptr(r8), rdx)?;
            a.dec(rax)?;
            a.jne(top)?;
            a.ret()
        });
        // What is left of a check.
        none(&|a| {
            let mut end = a.create_label();
            a.mov(rax, rcx)?;
            a.mul(rdx)?;
            a.seto(al)?;
            a.jo(end)?;
            a.ret()?;
            a.set_label(&mut end)?;
            a.ud2()
        });
        // One that was stored.
        none(&|a| {
            a.mov(rax, qword_ptr(rcx))?;
            a.mov(qword_ptr(rdx), rax)?;
            a.ret()
        });
        // An argument, as for a result that the caller makes room for.
        none(&|a| {
            a.push(rbx)?;
            a.mov(rbx, rcx)?;
            a.mov(qword_ptr(rbx), rdx)?;
            a.mov(rax, rbx)?;
            a.pop(rbx)?;
            a.ret()
        });
        // A constant, and a word taken off the stack.
        none(&|a| {
            a.mov(eax, 7)?;
            a.ret()
        });
        none(&|a| {
            a.pop(rax)?;
            a.ret()
        });
        // The same argument, in a frame that another register points to.
        none(&|a| {
            a.mov(rbx, rsp)?;
            a.mov(qword_ptr(rbx + 8), rcx)?;
            a.mov(rax, qword_ptr(rbx + 8))?;
            a.ret()
        });
        // On one way there is nothing.
        none(&|a| {
            let mut end = a.create_label();
            a.test(rcx, rcx)?;
            a.je(end)?;
            a.mov(rax, qword_ptr(rcx + 8))?;
            a.set_label(&mut end)?;
            a.ret()
        });
    }

    #[test]
    fn variables_that_are_only_written() {
        let written = |body: Body<'_>, change: &dyn Fn(&mut Image)| {
            let mut image = image(&[("main", body)]);
            let variable = |at, size, name: &str| Variable { address: DATA + at, size, name: name.to_owned() };
            image.variables = vec![variable(0, Some(8), "a"), variable(8, None, "b"), variable(16, Some(8), "c")];
            change(&mut image);
            names(&found(&image, &Types::default()).variables).into_iter().map(str::to_owned).collect::<Vec<_>>()
        };
        let writes = |body: Body<'_>| written(body, &|_| {});
        let twice: Body<'_> = &|a| {
            a.mov(qword_ptr(DATA), rax)?;
            a.mov(qword_ptr(DATA), rcx)?;
            a.add(qword_ptr(DATA + 16), 1)?;
            a.ret()
        };
        assert_eq!(writes(twice), ["a", "c"]);
        assert_eq!(written(twice, &|image| image.exported = vec![DATA]), ["c"]);
        // Other data has the address.
        let pointed = |image: &mut Image| {
            image.pointers = vec![DATA + 0x100];
            image.segments[1].bytes[0x100..0x108].copy_from_slice(&DATA.to_le_bytes());
        };
        assert_eq!(written(twice, &pointed), ["c"]);
        // Its flags or its old value go somewhere.
        assert_eq!(
            writes(&|a| {
                let mut end = a.create_label();
                a.dec(qword_ptr(DATA))?;
                a.je(end)?;
                a.xadd(qword_ptr(DATA + 16), rax)?;
                a.set_label(&mut end)?;
                a.ret()
            }),
            [""; 0]
        );
        // One read of two variables, the second of which has no size.
        assert_eq!(
            writes(&|a| {
                a.mov(qword_ptr(DATA), rax)?;
                a.mov(qword_ptr(DATA + 8), rax)?;
                a.mov(qword_ptr(DATA + 16), rax)?;
                a.movups(xmm0, iced_x86::code_asm::xmmword_ptr(DATA))?;
                a.ret()
            }),
            ["c"]
        );
    }

    #[test]
    fn fields_that_are_only_written() {
        let plain = || Type { name: "u64".into(), size: Some(8), kind: TypeKind::Plain };
        let part = |name: &str, offset| Part::new(name.to_owned(), offset, Some(0));
        let fields = TypeKind::Fields { word: "struct", fields: vec![part("len", 0), part("hits", 8), part("at", 16)] };
        let mut types = Types {
            list: vec![
                plain(),
                Type { name: "app::Store".into(), size: Some(24), kind: fields },
                Type { name: "".into(), size: Some(8), kind: TypeKind::Pointer(Some(1)) },
            ],
            ..Types::default()
        };
        let at = crate::types::At::Register(crate::values::Holder::General(crate::model::Reg(1)));
        let spans = [Span { from: function(0), to: function(1), at, part: None }];
        types.locals.push(function(0), Local { name: "store", of: Some(2), parameter: true, spans: &spans });
        types.globals.insert(DATA, Global { of: Some(1), source: None });
        let with = |body: Body<'_>| found(&image(&[("main", body), ("next", &|a| a.ret())]), &types);
        let found = with(&|a| {
            a.add(qword_ptr(rcx + 8), 1)?;
            a.mov(qword_ptr(rcx + 16), rdx)?;
            a.mov(rax, qword_ptr(rcx + 16))?;
            a.mov(qword_ptr(r8), rax)?;
            a.ret()
        });
        assert_eq!(names(&found.fields), ["app::Store.hits"]);
        assert_eq!(unused(&found, None, Some(20)), "fields that are only written: 1\napp::Store.hits    1 write\n");
        assert!(unused_json(&found, None).contains("\"name\": \"app::Store.hits\""));
        // A function outside of the file gets the store, or a part of it.
        for outside in [DATA + 0x200, function(1)] {
            let gives = with(&|a| {
                a.add(qword_ptr(rcx + 8), 1)?;
                a.mov(rax, qword_ptr(rcx + 16))?;
                a.call(outside)?;
                a.ret()
            });
            assert_eq!(names(&gives.fields), if outside == function(1) { vec!["app::Store.hits"] } else { vec![] });
        }
        // It can be what a pointer of which nothing is known leads to.
        let reads = with(&|a| {
            a.add(qword_ptr(rcx + 8), 1)?;
            a.mov(rax, qword_ptr(rcx + 16))?;
            a.mov(rax, qword_ptr(r8 + 8))?;
            a.ret()
        });
        assert_eq!(names(&reads.fields), [""; 0]);
    }

    #[test]
    fn a_build_where_nothing_is_found() {
        let image = image(&[("main", &|a| a.ret())]);
        let found = found(&image, &Types::default());
        assert_eq!(unused(&found, None, Some(20)), "nothing found\nno fields without debug information\n");
    }
}
