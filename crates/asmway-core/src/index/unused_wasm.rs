//! The results of WebAssembly functions that every caller drops.

use std::collections::BTreeMap;

use wasmparser::{BinaryReader, Operator, OperatorsReader};

use super::Index;
use super::unused::{Item, Unused};
use crate::model::{Image, Wasm};
use crate::names;
use crate::run::shares::Profile;

/// The calls of one function and whether anything takes its value.
#[derive(Default)]
struct Calls {
    at: Vec<u64>,
    used: bool,
}

pub(super) fn unused(index: &Index<'_>, image: &Image, wasm: &Wasm, profile: Option<&Profile>) -> Unused {
    let mut calls: BTreeMap<u64, Calls> = BTreeMap::new();
    for function in &image.functions {
        let bytes = usize::try_from(function.size).ok().and_then(|size| image.read(function.address, size));
        let Some(bytes) = bytes else { continue };
        let mut operators = OperatorsReader::new(BinaryReader::new(bytes, function.address));
        let mut last: Option<(u64, u64)> = None;
        while !operators.eof() {
            let at = operators.original_position();
            let Ok(operator) = operators.read() else { break };
            if let Some((target, call)) = last.take() {
                let seen = calls.entry(target).or_default();
                seen.at.push(call);
                seen.used |= !matches!(operator, Operator::Drop);
            }
            match operator {
                Operator::Call { function_index } => {
                    last = wasm.functions.get(function_index as usize).map(|&(_, target)| (target, at));
                }
                // The value is that of the caller too.
                Operator::ReturnCall { function_index } => {
                    if let Some(&(_, target)) = wasm.functions.get(function_index as usize) {
                        calls.entry(target).or_default().used = true;
                    }
                }
                _ => {}
            }
        }
    }
    let gives = |address| {
        let ty = wasm.functions.iter().find(|&&(_, one)| one == address).map(|&(ty, _)| ty);
        ty.and_then(|ty| wasm.types.get(ty)).is_some_and(|signature| signature.gives == 1)
    };
    let mut results = Vec::new();
    for function in &image.functions {
        let address = function.address;
        let Some(seen) = calls.get(&address).filter(|seen| !seen.used && !wasm.reached.contains(&address)) else {
            continue;
        };
        if !gives(address) {
            continue;
        }
        results.push(Item {
            name: names::display(image.name_at(address).unwrap_or_default()),
            address: Some(address),
            size: None,
            count: seen.at.len(),
            source: index.source_at(0, address),
            users: index.is_users(address),
            samples: profile.and_then(|profile| profile.within(address, address.saturating_add(function.size))),
        });
    }
    results.sort_by_key(|item| std::cmp::Reverse(item.samples));
    // Which parts of linear memory are read is not known.
    Unused { results, typed: true, ..Unused::default() }
}
