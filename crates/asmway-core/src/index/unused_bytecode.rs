//! What bytecode makes and does not use. A name of the runtime is no address, so nothing is missed through pointers;
//! reflection and serialization are not seen.

use std::collections::{BTreeMap, BTreeSet};

use super::Index;
use super::unused::{Item, Unused};
use crate::bytecode::{Act, Method};
use crate::model::Bytecode;
use crate::names;
use crate::run::shares::Profile;

/// The writes of a field and whether anything reads it, or the calls of a method and whether anything takes its value.
#[derive(Default)]
struct Seen {
    at: Vec<u64>,
    used: bool,
}

pub(super) fn unused(index: &Index<'_>, bytecode: &Bytecode, profile: Option<&Profile>) -> Unused {
    let mut fields: BTreeMap<u64, Seen> = BTreeMap::new();
    let mut calls: BTreeMap<u64, Seen> = BTreeMap::new();
    let mut taken = BTreeSet::new();
    for Method { ops, .. } in bytecode.methods.values() {
        for (at, op) in ops.iter().enumerate() {
            match op.act {
                Act::Field { address, write: true, .. } => fields.entry(address).or_default().at.push(op.address),
                Act::Field { address, .. } => fields.entry(address).or_default().used = true,
                Act::MethodRef { address, .. } => {
                    taken.insert(address);
                }
                Act::Call { target: Some(target), pushes: 1, .. } => {
                    let seen = calls.entry(target).or_default();
                    seen.at.push(op.address);
                    seen.used |= !matches!(ops.get(at + 1).map(|next| &next.act), Some(Act::Pop { .. }));
                }
                _ => {}
            }
        }
    }
    let Some(image) = index.files.first().map(|file| file.image) else { return Unused::default() };
    // One that is not private can be used by code beside the build.
    let shown = |name: &str, private: bool| {
        let name = names::display(name);
        if private { name } else { format!("{name} (not private)") }
    };
    let mut found = Unused { typed: true, runtime: true, ..Unused::default() };
    for (&address, member) in &bytecode.fields {
        let seen = fields.get(&address);
        if member.constant || taken.contains(&address) || seen.is_some_and(|seen| seen.used) {
            continue;
        }
        let Some(variable) = image.variables.iter().find(|variable| variable.address == address) else { continue };
        let writes = seen.map_or(&[][..], |seen| &seen.at);
        found.fields.push(Item {
            name: shown(&variable.name, member.private),
            address: None,
            size: None,
            count: writes.len(),
            source: writes.first().and_then(|&at| index.source_at(0, at)),
            users: true,
            samples: None,
        });
    }
    for (&address, member) in &bytecode.results {
        let Some(seen) = calls.get(&address).filter(|seen| !seen.used && !taken.contains(&address)) else { continue };
        let name = image.name_at(address).unwrap_or_default();
        found.results.push(Item {
            name: shown(name, member.private),
            address: Some(address),
            size: None,
            count: seen.at.len(),
            source: index.source_at(0, address),
            users: true,
            samples: profile.and_then(|profile| {
                let function = image.functions.iter().find(|function| function.address == address)?;
                profile.within(address, address.saturating_add(function.size))
            }),
        });
    }
    found.fields.sort_by(|one, other| one.name.cmp(&other.name));
    found.results.sort_by_key(|item| std::cmp::Reverse(item.samples));
    found
}
