//! DXIL as `dxc -dumpbin` writes it: LLVM IR as text. Each instruction becomes an operation of the shared loader of
//! bytecode that takes and gives nothing, so that only what it does and where it jumps is known.
//!
//! Reading and writing of resources are calls with their names, so that a comparison says when one appeared in a loop.
//! What the GPU runs is made of this by the driver: a finding says nothing of speed.

use std::collections::{BTreeMap, HashMap};

use super::LoadError;
use super::managed::Managed;
use crate::bytecode::{Act, Method, Op, Relation};
use crate::model::{Arch, Class, Frame, Image, Lines};

/// Deeper chains of inlining are taken for damage.
const MOST_INLINED: usize = 64;

pub(super) fn is_dxil(file: &[u8]) -> bool {
    file.starts_with(b";") && file.windows(TARGET.len()).any(|part| part == TARGET)
}

const TARGET: &[u8] = b"target triple = \"dxil";

/// An instruction before its jump targets have addresses.
struct Found<'a> {
    kind: Kind<'a>,
    /// The number of its location in the metadata.
    location: Option<u32>,
}

enum Kind<'a> {
    Plain(&'static str, Class),
    Call(String),
    Jump(&'a str),
    Branch(&'a str),
    Switch(Vec<&'a str>),
    Return,
    Unreachable,
    /// The value that a `switch` takes.
    Value,
}

impl<'a> Kind<'a> {
    /// The labels that it can go to.
    fn targets(&self) -> &[&'a str] {
        match self {
            Self::Jump(to) | Self::Branch(to) => std::slice::from_ref(to),
            Self::Switch(to) => to,
            _ => &[],
        }
    }
}

pub(super) fn load(file: &[u8]) -> Result<(Image, Lines), LoadError> {
    let text = std::str::from_utf8(file).map_err(|_| LoadError::Damaged("DXIL text"))?;
    let metadata = Metadata::read(text);
    let mut managed = Managed::default();
    let mut rows = text.lines();
    while let Some(row) = rows.next() {
        let Some(name) = row.strip_prefix("define ").and_then(defined) else { continue };
        let (found, labels) = body(&mut rows);
        // WHY: a jump to a label that was not found would make up a loop.
        if found.iter().any(|found| !found.kind.targets().iter().all(|label| labels.contains_key(label))) {
            return Err(LoadError::Damaged("DXIL label"));
        }
        let address = managed.method(name.to_owned(), &vec![0; found.len()]);
        let at = |label: &str| labels.get(label).map_or(address, |&index| address + index as u64);
        let ops =
            found.iter().zip(address..).map(|(found, address)| op(&mut managed, address, &found.kind, &at)).collect();
        managed.body(address, Method { ops, handlers: Vec::new() });
        lines(&mut managed, &metadata, address, &found);
    }
    managed.finish(Arch::Dxil)
}

/// The name in `void @fs_main() {`.
fn defined(rest: &str) -> Option<&str> {
    let after = rest.split_once('@')?.1;
    Some(after.split_once('(')?.0.trim_matches('"'))
}

/// The instructions of one function, and the index of the first one of each block by its label.
fn body<'a>(rows: &mut std::str::Lines<'a>) -> (Vec<Found<'a>>, HashMap<&'a str, usize>) {
    let mut found = Vec::new();
    let mut labels = HashMap::new();
    while let Some(row) = rows.next() {
        if row.starts_with('}') {
            break;
        }
        // An unnamed block is `; <label>:65`, a named one `name:`, both with the blocks before them after a `;`.
        if let Some(label) = row.strip_prefix("; <label>:") {
            labels.insert(label.split_whitespace().next().unwrap_or_default(), found.len());
            continue;
        }
        let Some(row) = row.strip_prefix("  ") else {
            let label = row.split(';').next().unwrap_or_default().trim_end();
            if let Some(label) = label.strip_suffix(':') {
                labels.insert(label.trim_matches('"'), found.len());
            }
            continue;
        };
        if let Some(cases) = row.strip_prefix("switch ") {
            let mut targets = targets(cases);
            let mut location = location(cases);
            if cases.trim_end().ends_with('[') {
                for case in rows.by_ref() {
                    if case.trim_start().starts_with(']') {
                        location = self::location(case);
                        break;
                    }
                    targets.extend(self::targets(case));
                }
            }
            found.push(Found { kind: Kind::Value, location });
            found.push(Found { kind: Kind::Switch(targets), location });
            continue;
        }
        instruction(row, &mut found);
    }
    (found, labels)
}

/// Each `label %x` of a row.
fn targets(row: &str) -> Vec<&str> {
    row.split("label %")
        .skip(1)
        .map(|rest| rest.split([',', ' ', ']']).next().unwrap_or_default().trim_matches('"'))
        .collect()
}

fn location(row: &str) -> Option<u32> {
    let rest = row.split_once("!dbg !")?.1;
    number(rest)
}

fn number(text: &str) -> Option<u32> {
    text.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok()
}

fn instruction<'a>(row: &'a str, found: &mut Vec<Found<'a>>) {
    let location = location(row);
    let row = row.split_once(" = ").filter(|_| row.starts_with('%')).map_or(row, |(_, value)| value);
    let row = row.strip_prefix("tail ").unwrap_or(row);
    let code = row.split_whitespace().next().unwrap_or_default();
    let kind = match code {
        "br" => match *targets(row) {
            [to] => Kind::Jump(to),
            [taken, other] => {
                found.push(Found { kind: Kind::Branch(taken), location });
                Kind::Jump(other)
            }
            _ => Kind::Unreachable,
        },
        "ret" => Kind::Return,
        "unreachable" => Kind::Unreachable,
        "call" => {
            let Some(call) = call(row) else { return };
            call
        }
        // A label of a source without a name, or an end of a list.
        "" => return,
        _ => {
            let (name, class) = plain(code);
            Kind::Plain(name, class)
        }
    };
    found.push(Found { kind, location });
}

/// `None`: it is only there for the debug information or the compiler.
fn call(row: &str) -> Option<Kind<'_>> {
    let (_, after) = row.split_once('@')?;
    let (callee, arguments) = after.split_once('(')?;
    let callee = callee.trim_matches('"');
    if callee.starts_with("llvm.dbg.") || callee.starts_with("llvm.lifetime.") {
        return None;
    }
    let Some(operation) = callee.strip_prefix("dx.op.") else { return Some(Kind::Call(callee.to_owned())) };
    let operation = operation.split('.').next().unwrap_or_default();
    // The first argument is the number of the operation: `i32 35`.
    let code = arguments.strip_prefix("i32 ").and_then(number).unwrap_or_default();
    Some(match (operation, code) {
        ("unary", 6) => Kind::Plain("fabs", Class::FloatOther),
        ("unary", 7) => Kind::Plain("saturate", Class::Compare),
        ("unary", 12..=20) => Kind::Plain("trig", Class::FloatOther),
        ("unary", 21) => Kind::Plain("exp", Class::FloatOther),
        ("unary", 22) => Kind::Plain("frc", Class::FloatOther),
        ("unary", 23) => Kind::Plain("log", Class::FloatOther),
        ("unary", 24) => Kind::Plain("sqrt", Class::FloatOther),
        ("unary", 25) => Kind::Plain("rsqrt", Class::FloatOther),
        ("unary", 26..=29) => Kind::Plain("round", Class::FloatOther),
        ("unary", 83..=86) => Kind::Call("derivative".to_owned()),
        ("binary", 35 | 37 | 39) => Kind::Plain("max", Class::Compare),
        ("binary", 36 | 38 | 40) => Kind::Plain("min", Class::Compare),
        ("tertiary", 46 | 47) => Kind::Plain("mad", Class::FloatFused),
        ("dot2" | "dot3" | "dot4", _) => Kind::Plain("dot", Class::FloatFused),
        ("loadInput", _) => Kind::Plain("loadInput", Class::Move),
        ("storeOutput", _) => Kind::Plain("storeOutput", Class::Move),
        ("createHandle", _) => Kind::Plain("createHandle", Class::Nothing),
        ("unary" | "binary" | "tertiary", _) => Kind::Plain("intrinsic", Class::Other),
        _ => Kind::Call(operation.to_owned()),
    })
}

fn plain(code: &str) -> (&'static str, Class) {
    match code {
        "fadd" => ("fadd", Class::FloatAdd),
        "fsub" => ("fsub", Class::FloatAdd),
        "fmul" => ("fmul", Class::FloatMul),
        "fdiv" => ("fdiv", Class::FloatDiv),
        "frem" => ("frem", Class::FloatDiv),
        "add" => ("add", Class::IntAdd),
        "sub" => ("sub", Class::IntAdd),
        "mul" => ("mul", Class::IntMul),
        "sdiv" => ("sdiv", Class::IntDiv),
        "udiv" => ("udiv", Class::IntDiv),
        "srem" => ("srem", Class::IntDiv),
        "urem" => ("urem", Class::IntDiv),
        "and" => ("and", Class::Logic),
        "or" => ("or", Class::Logic),
        "xor" => ("xor", Class::Logic),
        "shl" => ("shl", Class::Shift),
        "lshr" => ("lshr", Class::Shift),
        "ashr" => ("ashr", Class::Shift),
        "fptosi" => ("fptosi", Class::Convert),
        "fptoui" => ("fptoui", Class::Convert),
        "sitofp" => ("sitofp", Class::Convert),
        "uitofp" => ("uitofp", Class::Convert),
        "fpext" => ("fpext", Class::Convert),
        "fptrunc" => ("fptrunc", Class::Convert),
        "icmp" => ("icmp", Class::Compare),
        "fcmp" => ("fcmp", Class::Compare),
        "select" => ("select", Class::Compare),
        "phi" => ("phi", Class::Move),
        "load" => ("load", Class::Move),
        "store" => ("store", Class::Move),
        "getelementptr" => ("getelementptr", Class::Move),
        "extractvalue" => ("extractvalue", Class::Move),
        "insertvalue" => ("insertvalue", Class::Move),
        "bitcast" => ("bitcast", Class::Move),
        "zext" => ("zext", Class::Move),
        "sext" => ("sext", Class::Move),
        "trunc" => ("trunc", Class::Move),
        "alloca" => ("alloca", Class::Nothing),
        _ => ("instruction", Class::Other),
    }
}

fn op(managed: &mut Managed, address: u64, kind: &Kind<'_>, at: &impl Fn(&str) -> u64) -> Op {
    let (name, operand, act) = match kind {
        Kind::Plain(name, class) => (*name, None, Act::Plain { class: *class, pops: 0, pushes: 0, wide: false }),
        Kind::Call(callee) => {
            let target = Some(managed.name(callee));
            ("call", Some(callee.as_str().into()), Act::Call { target, pops: 0, pushes: 0, wide: false })
        }
        Kind::Jump(to) => ("br", None, Act::Jump(at(to))),
        Kind::Branch(to) => ("br_if", None, Act::Branch { to: at(to), relation: Relation::True, pops: 0 }),
        Kind::Switch(to) => ("switch", None, Act::Switch(to.iter().map(|to| at(to)).collect())),
        Kind::Return => ("ret", None, Act::Return { pops: 0 }),
        Kind::Unreachable => ("unreachable", None, Act::Throw),
        Kind::Value => ("value", None, Act::Constant { value: None, wide: false }),
    };
    Op { address, len: 1, name, operand, act }
}

/// The nodes of the debug information that say where an instruction came from, each by its number.
struct Metadata<'a> {
    nodes: HashMap<u32, &'a str>,
}

impl<'a> Metadata<'a> {
    fn read(text: &'a str) -> Self {
        let nodes = text
            .lines()
            .filter_map(|row| {
                let (id, node) = row.strip_prefix('!')?.split_once(" = ")?;
                Some((id.parse().ok()?, node.strip_prefix("distinct ").unwrap_or(node)))
            })
            .collect();
        Self { nodes }
    }

    fn node(&self, id: u32, field: &str) -> Option<u32> {
        number(field_of(self.nodes.get(&id)?, field)?.strip_prefix('!')?)
    }

    /// The function and the file of a scope, which can be a block inside one.
    fn scope(&self, mut id: u32) -> (Option<&'a str>, Option<&'a str>) {
        let mut file = None;
        for _ in 0..MOST_INLINED {
            let Some(&node) = self.nodes.get(&id) else { break };
            file = file.or_else(|| {
                let file = *self.nodes.get(&self.node(id, "file")?)?;
                quoted(field_of(file, "filename")?)
            });
            if node.starts_with("!DISubprogram(") {
                return (field_of(node, "name").and_then(quoted), file);
            }
            let Some(outer) = self.node(id, "scope") else { break };
            id = outer;
        }
        (None, file)
    }
}

/// What follows `field: ` in a node.
fn field_of<'a>(node: &'a str, field: &str) -> Option<&'a str> {
    let inside = node.split_once('(')?.1;
    inside.split(", ").find_map(|part| part.strip_prefix(field)?.strip_prefix(": "))
}

fn quoted(value: &str) -> Option<&str> {
    value.strip_prefix('"')?.split('"').next()
}

fn lines(managed: &mut Managed, metadata: &Metadata<'_>, address: u64, found: &[Found<'_>]) {
    let mut functions: BTreeMap<&str, usize> = BTreeMap::new();
    let mut known: HashMap<u32, Vec<Frame>> = HashMap::new();
    for (found, address) in found.iter().zip(address..) {
        let Some(location) = found.location else { continue };
        let frames = known.entry(location).or_insert_with(|| {
            let mut frames = Vec::new();
            let mut next = Some(location);
            while let Some(id) = next.filter(|_| frames.len() < MOST_INLINED) {
                let line = metadata.nodes.get(&id).and_then(|node| number(field_of(node, "line")?)).unwrap_or(0);
                let (function, file) = metadata.node(id, "scope").map_or((None, None), |scope| metadata.scope(scope));
                let function = function.map(|name| *functions.entry(name).or_insert_with(|| managed.function(name)));
                let file = file.map(|name| managed.file(name));
                frames.push(Frame { file, line, function });
                next = metadata.node(id, "inlinedAt");
            }
            frames
        });
        managed.frames(address..address + 1, frames);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Flow;

    const SHADER: &str = r#";
; shader
target triple = "dxil-ms-dx"

define void @fs_main() {
  %1 = call i32 @dx.op.loadInput.i32(i32 4, i32 0), !dbg !10
  br label %2

; <label>:2                                       ; preds = %2, %0
  %3 = phi i32 [ 0, %0 ], [ %5, %2 ]
  %4 = call float @dx.op.sampleLevel.f32(i32 62, i32 %3), !dbg !11 ; line:3 col:1
  call void @llvm.dbg.value(metadata float %4, i64 0), !dbg !11
  %5 = add i32 %3, 1
  %6 = icmp slt i32 %5, %1
  br i1 %6, label %2, label %7

; <label>:7                                       ; preds = %2
  ret void
}

!1 = !DIFile(filename: "a.hlsl", directory: "")
!2 = distinct !DISubprogram(name: "fs_main", scope: !1, file: !1, line: 9)
!3 = distinct !DISubprogram(name: "tap", scope: !1, file: !1, line: 1)
!10 = !DILocation(line: 10, column: 1, scope: !2)
!11 = !DILocation(line: 3, column: 1, scope: !3, inlinedAt: !12)
!12 = !DILocation(line: 11, column: 1, scope: !2)
"#;

    #[test]
    fn instructions_blocks_and_the_chain_of_inlining() {
        assert!(is_dxil(SHADER.as_bytes()));
        let (image, lines) = load(SHADER.as_bytes()).unwrap();
        let function = image.functions.first().unwrap();
        assert_eq!(function.name.as_deref(), Some("fs_main"));
        let insns = crate::isa::decode(&image, function);
        // The call for the debug information is left out, the branch of two ways is two instructions.
        assert_eq!(insns.len(), 9);
        let header = function.address + 2;
        assert!(insns.iter().any(|insn| insn.flow == Flow::Branch(header)));
        let calls: Vec<_> = insns
            .iter()
            .filter_map(|insn| match insn.flow {
                Flow::Call(target) => image.name_at(target?),
                _ => None,
            })
            .collect();
        assert_eq!(calls, ["sampleLevel"]);
        let frames = lines.at(function.address + 3);
        let named: Vec<_> = frames.iter().map(|f| (lines.functions[f.function.unwrap()].as_str(), f.line)).collect();
        assert_eq!(named, [("tap", 3), ("fs_main", 11)]);
    }
}
