//! What the loaders of JVM classes and .NET assemblies build their image with.

use std::collections::{BTreeMap, HashMap};

use super::LoadError;
use crate::bytecode::Method;
use crate::model::{Arch, Bytecode, Frame, Function, Image, LineRange, Lines, Member, Segment, Variable};

/// The code of all methods is one segment from here.
const CODE: u64 = 0x1000;
/// Fields, 8 bytes each.
const FIELDS: u64 = 1 << 32;
/// Named by the build and not in it.
const OUTSIDE: u64 = 1 << 40;
/// More names than any build has.
const MOST_NAMES: usize = 1 << 22;

#[derive(Default)]
pub(super) struct Managed {
    code: Vec<u8>,
    functions: Vec<Function>,
    methods: BTreeMap<u64, Method>,
    names: BTreeMap<u64, String>,
    by_name: HashMap<String, u64>,
    variables: Vec<Variable>,
    fields: HashMap<String, u64>,
    members: BTreeMap<u64, Member>,
    tokens: BTreeMap<u32, u64>,
    results: BTreeMap<u64, Member>,
    outside: u64,
    lines: Lines,
    files: HashMap<String, usize>,
}

impl Managed {
    /// Takes the code of a method and gives its address. A method without code, such as an abstract one, is only named.
    pub(super) fn method(&mut self, name: String, code: &[u8]) -> u64 {
        if code.is_empty() {
            return self.name(&name);
        }
        let address = CODE + self.code.len() as u64;
        self.code.extend_from_slice(code);
        self.names.insert(address, name.clone());
        self.by_name.entry(name.clone()).or_insert(address);
        self.functions.push(Function { address, size: code.len() as u64, name: Some(name) });
        address
    }

    pub(super) fn body(&mut self, address: u64, method: Method) {
        self.methods.insert(address, method);
    }

    /// The address of the method of the build with this name.
    pub(super) fn defined(&self, name: &str) -> Option<u64> {
        self.by_name.get(name).copied().filter(|&address| address < OUTSIDE)
    }

    /// The address of a name that code refers to: that of the method in the build, or else one past it.
    pub(super) fn name(&mut self, name: &str) -> u64 {
        if let Some(&address) = self.by_name.get(name) {
            return address;
        }
        let address = OUTSIDE + self.outside;
        if self.by_name.len() < MOST_NAMES {
            self.outside += 1;
            self.names.insert(address, name.to_owned());
            self.by_name.insert(name.to_owned(), address);
        }
        address
    }

    /// Declares a field of the build.
    pub(super) fn field(&mut self, name: String, member: Member) {
        if self.fields.len() < MOST_NAMES && !self.fields.contains_key(&name) {
            let address = FIELDS + 8 * self.variables.len() as u64;
            self.fields.insert(name.clone(), address);
            self.members.insert(address, member);
            self.variables.push(Variable { address, size: Some(8), name });
        }
    }

    /// Says which number a method has in the build.
    pub(super) fn token(&mut self, token: u32, address: u64) {
        self.tokens.insert(token, address);
    }

    /// Says of a method of the build that every caller of its value can be found.
    pub(super) fn result(&mut self, address: u64, member: Member) {
        if address < OUTSIDE {
            self.results.insert(address, member);
        }
    }

    pub(super) fn field_address(&mut self, name: &str) -> u64 {
        match self.fields.get(name) {
            Some(&address) => address,
            None => self.name(name),
        }
    }

    pub(super) fn file(&mut self, name: &str) -> usize {
        if let Some(&at) = self.files.get(name) {
            return at;
        }
        self.lines.files.push(name.to_owned());
        self.files.insert(name.to_owned(), self.lines.files.len() - 1);
        self.lines.files.len() - 1
    }

    /// The source of a part of a method. Ranges come in the order of the addresses.
    pub(super) fn line(&mut self, function: usize, file: usize, line: u32, range: std::ops::Range<u64>) {
        if range.start < range.end {
            let frames = [Frame { file: Some(file), line, function: Some(function) }];
            self.lines.ranges.push(LineRange { address: range.start, end: range.end, frames: &frames });
        }
    }

    /// The source of a part of a method that other functions were inlined into, the innermost one first.
    pub(super) fn frames(&mut self, range: std::ops::Range<u64>, frames: &[Frame]) {
        if range.start < range.end && !frames.is_empty() {
            self.lines.ranges.push(LineRange { address: range.start, end: range.end, frames });
        }
    }

    /// The number that `line` takes for the method.
    pub(super) fn function(&mut self, name: &str) -> usize {
        self.lines.functions.push(name.to_owned());
        self.lines.functions.len() - 1
    }

    pub(super) fn finish(self, arch: Arch) -> Result<(Image, Lines), LoadError> {
        if self.functions.is_empty() {
            return Err(LoadError::NoCode);
        }
        let mut segments = vec![Segment { address: CODE, bytes: self.code, executable: true, writable: false }];
        if !self.variables.is_empty() {
            let bytes = vec![0; 8 * self.variables.len()];
            segments.push(Segment { address: FIELDS, bytes, executable: false, writable: true });
        }
        let exported = self.functions.iter().map(|function| function.address).collect();
        let image = Image {
            arch,
            segments,
            functions: self.functions,
            names: self.names,
            variables: self.variables,
            exported,
            bytecode: Some(Bytecode {
                methods: self.methods,
                tokens: self.tokens,
                fields: self.members,
                results: self.results,
                precompiled: Default::default(),
            }),
            ..Image::default()
        };
        let mut lines = self.lines;
        lines.ranges = lines.ranges.flat();
        Ok((image, lines))
    }
}
