//! WebAssembly modules.

use std::collections::BTreeMap;

use wasmparser::{
    CompositeInnerType, ElementItems, Encoding, ExternalKind, KnownCustom, Name, Operator, Parser, Payload, TypeRef,
};

use super::LoadError;
use crate::model::{Arch, Function, Image, Segment, Signature, Wasm};

const DAMAGED: LoadError = LoadError::Damaged("WebAssembly module");

/// The code of all functions is one segment, at its offset in the file.
pub(super) fn load(file: &[u8]) -> Result<Image, LoadError> {
    let mut types = Vec::new();
    // The type and the name of each imported function.
    let mut imports = Vec::new();
    let mut declared = Vec::new();
    // The address and the size of each body.
    let mut bodies = Vec::new();
    let mut segments = Vec::new();
    let mut exported = BTreeMap::new();
    let mut reached: Vec<u32> = Vec::new();
    let mut named = BTreeMap::new();

    for payload in Parser::new(0).parse_all(file) {
        match payload.map_err(damaged)? {
            Payload::Version { encoding: Encoding::Component, .. } => return Err(LoadError::Format),
            Payload::TypeSection(reader) => {
                for group in reader {
                    types.extend(group.map_err(damaged)?.into_types().map(|sub| match sub.composite_type.inner {
                        CompositeInnerType::Func(ty) => Signature {
                            takes: u32::try_from(ty.params().len()).unwrap_or(u32::MAX),
                            gives: u32::try_from(ty.results().len()).unwrap_or(u32::MAX),
                        },
                        _ => Signature::default(),
                    }));
                }
            }
            Payload::ImportSection(reader) => {
                for import in reader.into_imports() {
                    let import = import.map_err(damaged)?;
                    if let TypeRef::Func(ty) | TypeRef::FuncExact(ty) = import.ty {
                        imports.push((ty, format!("{}.{}", import.module, import.name)));
                    }
                }
            }
            Payload::FunctionSection(reader) => {
                for ty in reader {
                    declared.push(ty.map_err(damaged)?);
                }
            }
            Payload::ExportSection(reader) => {
                for export in reader {
                    let export = export.map_err(damaged)?;
                    if matches!(export.kind, ExternalKind::Func | ExternalKind::FuncExact) && !export.name.is_empty() {
                        exported.entry(export.index).or_insert(export.name);
                    }
                    if matches!(export.kind, ExternalKind::Func | ExternalKind::FuncExact) {
                        reached.push(export.index);
                    }
                }
            }
            Payload::ElementSection(reader) => {
                for element in reader {
                    match element.map_err(damaged)?.items {
                        ElementItems::Functions(functions) => {
                            for index in functions {
                                reached.push(index.map_err(damaged)?);
                            }
                        }
                        ElementItems::Expressions(_, expressions) => {
                            for expression in expressions {
                                let operators = expression.map_err(damaged)?.get_operators_reader();
                                for operator in operators {
                                    if let Operator::RefFunc { function_index } = operator.map_err(damaged)? {
                                        reached.push(function_index);
                                    }
                                }
                            }
                        }
                    }
                }
            }
            Payload::StartSection { func, .. } => reached.push(func),
            Payload::CodeSectionStart { unchecked_range, .. } => {
                let start = usize::try_from(unchecked_range.start).map_err(damaged)?;
                let end = usize::try_from(unchecked_range.end).map_err(damaged)?;
                segments.push(Segment {
                    address: unchecked_range.start,
                    bytes: file.get(start..end).ok_or(DAMAGED)?.to_vec(),
                    executable: true,
                    writable: false,
                });
            }
            Payload::CodeSectionEntry(body) => {
                let start = body.get_binary_reader_for_operators().map_err(damaged)?.original_position();
                let size = body.range().end.checked_sub(start).filter(|&size| size > 0).ok_or(DAMAGED)?;
                bodies.push((start, size));
            }
            Payload::CustomSection(section) => {
                // Names are optional, so a name section that cannot be read ends where it breaks.
                if let KnownCustom::Name(subsections) = section.as_known() {
                    for subsection in subsections.map_while(Result::ok) {
                        if let Name::Function(map) = subsection {
                            for naming in map.map_while(Result::ok) {
                                if !naming.name.is_empty() {
                                    named.entry(naming.index).or_insert(naming.name);
                                }
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
    if declared.len() != bodies.len() {
        return Err(DAMAGED);
    }

    let mut names = BTreeMap::new();
    let mut index_space = Vec::new();
    for (index, (ty, import)) in (0u32..).zip(&imports) {
        // Past the end of the file, where no code is.
        let address = (file.len() as u64).saturating_add(u64::from(index));
        names.insert(address, named.get(&index).map_or_else(|| import.clone(), |&name| name.to_owned()));
        index_space.push((*ty as usize, address));
    }
    let mut functions = Vec::new();
    for (index, (ty, (address, size))) in (imports.len()..).zip(declared.into_iter().zip(bodies)) {
        let name = u32::try_from(index)
            .ok()
            .and_then(|index| named.get(&index).or_else(|| exported.get(&index)))
            .map(|&name| name.to_owned());
        if let Some(name) = &name {
            names.insert(address, name.clone());
        }
        functions.push(Function { address, size, name });
        index_space.push((ty as usize, address));
    }

    Ok(Image {
        arch: Arch::Wasm,
        segments,
        functions,
        base: 0,
        names,
        wasm: Some(Wasm {
            reached: reached.iter().filter_map(|&at| Some(index_space.get(at as usize)?.1)).collect(),
            types,
            functions: index_space,
        }),
        ..Image::default()
    })
}

fn damaged<E>(_: E) -> LoadError {
    DAMAGED
}

#[cfg(test)]
mod tests {
    use super::*;

    fn module(sections: &[(u8, &[u8])]) -> Vec<u8> {
        let mut file = b"\0asm\x01\0\0\0".to_vec();
        for &(id, content) in sections {
            file.extend([id, u8::try_from(content.len()).unwrap()]);
            file.extend(content);
        }
        file
    }

    /// An imported function `env.f`, one exported as `k` and one that the name section calls `s`.
    fn sample() -> Vec<u8> {
        module(&[
            (1, &[1, 0x60, 1, 0x7f, 1, 0x7f]),
            (2, b"\x01\x03env\x01f\x00\x00"),
            (3, &[2, 0, 0]),
            (7, b"\x01\x01k\x00\x01"),
            (10, &[2, 4, 1, 2, 0x7f, 0x0b, 2, 0, 0x0b]),
            (0, b"\x04name\x01\x04\x01\x02\x01s"),
        ])
    }

    #[test]
    fn functions_are_at_their_first_operator() {
        let file = sample();
        let image = load(&file).unwrap();
        let function = |address, name: &str| Function { address, size: 1, name: Some(name.to_owned()) };
        assert_eq!(image.arch, Arch::Wasm);
        assert_eq!(image.base, 0);
        assert_eq!(image.functions, [function(46, "k"), function(49, "s")]);
        let code = Segment { address: 41, bytes: file[41..50].to_vec(), executable: true, writable: false };
        assert_eq!(image.segments, [code]);
        let names = [(46, "k"), (49, "s"), (63, "env.f")].map(|(address, name)| (address, name.to_owned()));
        assert_eq!(image.names, BTreeMap::from(names));
        let wasm = image.wasm.unwrap();
        assert_eq!(wasm.types, [Signature { takes: 1, gives: 1 }]);
        assert_eq!(wasm.functions, [(0, 63), (0, 46), (0, 49)]);
    }

    #[test]
    fn components_and_damaged_modules() {
        assert_eq!(load(b"\0asm\x0d\0\x01\0"), Err(LoadError::Format));
        assert_eq!(load(b"\0asm"), Err(DAMAGED));
        assert_eq!(load(b"\0asm\x02\0\0\0"), Err(DAMAGED));
        let file = sample();
        assert_eq!(load(&file[..file.len() - 1]), Err(DAMAGED));
        assert_eq!(load(&file[..45]), Err(DAMAGED));
        // A function that is declared and has no body.
        assert_eq!(load(&module(&[(1, &[1, 0x60, 0, 0]), (3, &[1, 0])])), Err(DAMAGED));
        // A name section that breaks off is no damage.
        let image = load(&module(&[(0, b"\x04name\x01\x09\x01")])).unwrap();
        assert!(image.names.is_empty());
    }
}
