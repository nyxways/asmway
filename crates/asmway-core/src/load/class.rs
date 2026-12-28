//! Classes of the JVM, alone or in a jar. Bytes of a class are read by the JVM specification, chapter 4.

use std::collections::HashMap;

use super::LoadError;
use super::managed::Managed;
use super::zip;
use crate::bytecode::{Act, Method, Op, Relation};
use crate::model::{Arch, Class as Work, Image, Lines, Member};

const DAMAGED: LoadError = LoadError::Damaged("class file");

pub(super) fn load_class(file: &[u8]) -> Result<(Image, Lines), LoadError> {
    build(&[file])
}

pub(super) fn load_jar(file: &[u8]) -> Result<(Image, Lines), LoadError> {
    // The versions of a multi-release jar would give every method a second time.
    let classes = zip::files(file, |name| name.ends_with(".class") && !name.starts_with("META-INF/versions/"))?;
    build(&classes.iter().map(Vec::as_slice).collect::<Vec<_>>())
}

fn build(files: &[&[u8]]) -> Result<(Image, Lines), LoadError> {
    let classes = files.iter().map(|file| parse(file).ok_or(DAMAGED)).collect::<Result<Vec<_>, _>>()?;
    let mut managed = Managed::default();
    let mut addresses = Vec::new();
    for class in &classes {
        for (field, member) in &class.fields {
            managed.field(format!("{}.{field}", class.name), *member);
        }
        for method in &class.methods {
            let code = method.code.as_ref().map_or(&[][..], |code| code.bytes);
            let address = managed.method(method.name.clone(), code);
            if let Some(member) = method.result {
                managed.result(address, member);
            }
            addresses.push(address);
        }
    }
    let mut addresses = addresses.into_iter();
    let hierarchy = Hierarchy::new(&classes);
    for class in &classes {
        let source = class.source.as_deref().map(|source| {
            let folder =
                class.name.rsplit_once('.').map_or(String::new(), |(package, _)| package.replace('.', "/") + "/");
            managed.file(&(folder + source))
        });
        for method in &class.methods {
            let Some(address) = addresses.next() else { break };
            let Some(code) = &method.code else { continue };
            let ops = decode(class, &hierarchy, code, address, &mut managed).ok_or(DAMAGED)?;
            let handlers = code.handlers.iter().map(|&at| (address + u64::from(at), 1)).collect();
            if let Some(source) = source
                && !code.lines.is_empty()
            {
                let function = managed.function(&method.name);
                let end = code.bytes.len() as u64;
                let starts = code.lines.iter().skip(1).map(|&(at, _)| u64::from(at)).chain([end]);
                for (&(from, line), to) in code.lines.iter().zip(starts) {
                    managed.line(function, source, u32::from(line), address + u64::from(from)..address + to);
                }
            }
            managed.body(address, Method { ops, handlers });
        }
    }
    managed.finish(Arch::Jvm)
}

/// The classes of the build by name.
struct Hierarchy<'c>(HashMap<&'c str, &'c ClassFile<'c>>);

impl<'c> Hierarchy<'c> {
    fn new(classes: &'c [ClassFile<'c>]) -> Self {
        Self(classes.iter().map(|class| (class.name.as_str(), class)).collect())
    }

    /// The member by the name of the class that declares it: code names the class that it has, which can inherit it.
    fn declared(&self, class: &str, member: &str, has: impl Fn(&ClassFile<'_>, &str) -> bool) -> String {
        let mut wait = vec![class];
        // A damaged build can have a class above itself.
        for at in 0..64 {
            let Some(one) = wait.get(at).and_then(|&name| self.0.get(name)) else { continue };
            if has(one, member) {
                return format!("{}.{member}", one.name);
            }
            wait.extend(one.above.iter().map(String::as_str));
        }
        format!("{class}.{member}")
    }
}

#[derive(Clone, Copy)]
pub(super) struct Reader<'a>(pub(super) &'a [u8]);

impl<'a> Reader<'a> {
    fn bytes(&mut self, count: usize) -> Option<&'a [u8]> {
        let (found, rest) = self.0.split_at_checked(count)?;
        self.0 = rest;
        Some(found)
    }

    fn u8(&mut self) -> Option<u8> {
        Some(*self.bytes(1)?.first()?)
    }

    fn u16(&mut self) -> Option<u16> {
        Some(u16::from_be_bytes(*self.bytes(2)?.first_chunk()?))
    }

    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_be_bytes(*self.bytes(4)?.first_chunk()?))
    }
}

enum Constant {
    Other,
    Text(String),
    Int(i32),
    Float(f32),
    Long(i64),
    Double(f64),
    /// A class, a string or a method type: the number of its text.
    Class(u16),
    String(u16),
    MethodType,
    /// A field or a method: the class and the name with its type.
    Member(u16, u16),
    NameAndType(u16, u16),
    Handle(u16),
    /// The bootstrap method and the name with its type.
    Dynamic(u16, u16),
}

struct ClassFile<'a> {
    name: String,
    pool: Vec<Constant>,
    fields: Vec<(String, Member)>,
    /// The class above it, and its interfaces.
    above: Vec<String>,
    methods: Vec<Declared<'a>>,
    source: Option<String>,
    /// The handle and the arguments of each bootstrap method.
    bootstraps: Vec<(u16, Vec<u16>)>,
}

struct Declared<'a> {
    name: String,
    /// Set where the method gives a value back that only code which names it can get.
    result: Option<Member>,
    code: Option<Code<'a>>,
}

struct Code<'a> {
    bytes: &'a [u8],
    handlers: Vec<u16>,
    /// Where each line starts, sorted.
    lines: Vec<(u16, u16)>,
    /// From where to where a slot has which name.
    locals: Vec<Local>,
}

struct Local {
    from: usize,
    to: usize,
    slot: u32,
    name: String,
}

impl ClassFile<'_> {
    fn text(&self, at: u16) -> Option<&str> {
        match self.pool.get(usize::from(at))? {
            Constant::Text(text) => Some(text),
            _ => None,
        }
    }

    fn class(&self, at: u16) -> Option<String> {
        match self.pool.get(usize::from(at))? {
            &Constant::Class(name) => Some(class_name(self.text(name)?)),
            _ => None,
        }
    }

    fn name_and_type(&self, at: u16) -> Option<(&str, &str)> {
        match self.pool.get(usize::from(at))? {
            &Constant::NameAndType(name, of) => Some((self.text(name)?, self.text(of)?)),
            _ => None,
        }
    }

    /// The class, the name and the descriptor of a field or a method.
    fn member(&self, at: u16) -> Option<(String, &str, &str)> {
        match self.pool.get(usize::from(at))? {
            &Constant::Member(class, name_and_type) => {
                let (name, of) = self.name_and_type(name_and_type)?;
                Some((self.class(class)?, name, of))
            }
            _ => None,
        }
    }
}

fn parse(file: &[u8]) -> Option<ClassFile<'_>> {
    let mut reader = Reader(file);
    if reader.u32()? != 0xcafe_babe {
        return None;
    }
    reader.u32()?;
    let count = reader.u16()?;
    let mut pool = vec![Constant::Other];
    while pool.len() < usize::from(count) {
        let tag = reader.u8()?;
        let entry = match tag {
            1 => {
                let len = reader.u16()?;
                Constant::Text(String::from_utf8_lossy(reader.bytes(len.into())?).into_owned())
            }
            3 => Constant::Int(reader.u32()?.cast_signed()),
            4 => Constant::Float(f32::from_bits(reader.u32()?)),
            5 | 6 => {
                let bits = u64::from(reader.u32()?) << 32 | u64::from(reader.u32()?);
                pool.push(if tag == 5 {
                    Constant::Long(bits.cast_signed())
                } else {
                    Constant::Double(f64::from_bits(bits))
                });
                // It takes two numbers.
                Constant::Other
            }
            7 => Constant::Class(reader.u16()?),
            8 => Constant::String(reader.u16()?),
            9..=11 => Constant::Member(reader.u16()?, reader.u16()?),
            12 => Constant::NameAndType(reader.u16()?, reader.u16()?),
            15 => {
                reader.u8()?;
                Constant::Handle(reader.u16()?)
            }
            16 => {
                reader.u16()?;
                Constant::MethodType
            }
            17 | 18 => Constant::Dynamic(reader.u16()?, reader.u16()?),
            19 | 20 => {
                reader.u16()?;
                Constant::Other
            }
            _ => return None,
        };
        pool.push(entry);
    }
    let mut class = ClassFile {
        name: String::new(),
        pool,
        fields: Vec::new(),
        above: Vec::new(),
        methods: Vec::new(),
        source: None,
        bootstraps: Vec::new(),
    };
    reader.u16()?;
    class.name = class.class(reader.u16()?)?;
    let above = class.class(reader.u16()?);
    class.above.extend(above);
    for _ in 0..reader.u16()? {
        let interface = class.class(reader.u16()?)?;
        class.above.push(interface);
    }
    for _ in 0..reader.u16()? {
        let access = reader.u16()?;
        let name = reader.u16()?;
        reader.u16()?;
        let name = class.text(name)?.to_owned();
        let mut constant = false;
        attributes(&mut reader, &class, |attribute, _| {
            constant |= attribute == "ConstantValue";
            Some(())
        })?;
        // Those that the compiler added are not of the source.
        constant |= access & 0x1000 != 0;
        class.fields.push((name, Member { private: access & 2 != 0, constant }));
    }
    for _ in 0..reader.u16()? {
        let access = reader.u16()?;
        let name = reader.u16()?;
        let of = reader.u16()?;
        let mut full = method_name(&class.name, class.text(name)?, class.text(of)?)?;
        // A bridge has the parameters of the method that it hands on to.
        if access & 0x40 != 0 {
            full.push_str(" [bridge]");
        }
        let mut code = None;
        attributes(&mut reader, &class, |attribute, content| {
            if attribute == "Code" {
                code = Some(parse_code(&class, content)?);
            }
            Some(())
        })?;
        // Private or static, not added by the compiler, and not void.
        let direct = access & (0x2 | 0x8) != 0 && access & 0x1040 == 0;
        let gives = !class.text(of)?.ends_with(")V");
        let result = (direct && gives).then_some(Member { private: access & 2 != 0, constant: false });
        class.methods.push(Declared { name: full, result, code });
    }
    let mut source = None;
    let mut bootstraps = Vec::new();
    attributes(&mut reader, &class, |attribute, mut content| {
        match attribute {
            "SourceFile" => source = Some(class.text(content.u16()?)?.to_owned()),
            "BootstrapMethods" => {
                for _ in 0..content.u16()? {
                    let handle = content.u16()?;
                    let arguments = (0..content.u16()?).map(|_| content.u16()).collect::<Option<_>>()?;
                    bootstraps.push((handle, arguments));
                }
            }
            _ => {}
        }
        Some(())
    })?;
    class.source = source;
    class.bootstraps = bootstraps;
    Some(class)
}

fn attributes<'a>(
    reader: &mut Reader<'a>,
    class: &ClassFile<'_>,
    mut each: impl FnMut(&str, Reader<'a>) -> Option<()>,
) -> Option<()> {
    for _ in 0..reader.u16()? {
        let name = reader.u16()?;
        let len = usize::try_from(reader.u32()?).ok()?;
        let content = Reader(reader.bytes(len)?);
        each(class.text(name)?, content)?;
    }
    Some(())
}

fn parse_code<'a>(class: &ClassFile<'_>, mut content: Reader<'a>) -> Option<Code<'a>> {
    content.u32()?;
    let len = usize::try_from(content.u32()?).ok()?;
    let bytes = content.bytes(len)?;
    let mut handlers = Vec::new();
    for _ in 0..content.u16()? {
        content.u32()?;
        handlers.push(content.u16()?);
        content.u16()?;
    }
    handlers.sort_unstable();
    handlers.dedup();
    let mut lines = Vec::new();
    let mut locals = Vec::new();
    attributes(&mut content, class, |attribute, mut content| {
        match attribute {
            "LineNumberTable" => {
                for _ in 0..content.u16()? {
                    lines.push((content.u16()?, content.u16()?));
                }
            }
            "LocalVariableTable" => {
                for _ in 0..content.u16()? {
                    let from = usize::from(content.u16()?);
                    let to = from + usize::from(content.u16()?);
                    let name = class.text(content.u16()?)?.to_owned();
                    content.u16()?;
                    let slot = content.u16()?.into();
                    locals.push(Local { from, to, slot, name });
                }
            }
            _ => {}
        }
        Some(())
    })?;
    lines.sort_unstable();
    Some(Code { bytes, handlers, lines, locals })
}

/// `java/util/List` as `java.util.List`, and an array such as `[I` as `int[]`.
fn class_name(internal: &str) -> String {
    if internal.starts_with('[')
        && let Some((name, "")) = type_name(internal)
    {
        return name;
    }
    internal.replace('/', ".")
}

/// The first type of a descriptor, as Java writes it, and the rest.
fn type_name(descriptor: &str) -> Option<(String, &str)> {
    let dimensions = descriptor.len() - descriptor.trim_start_matches('[').len();
    let rest = descriptor.get(dimensions..)?;
    let first = rest.chars().next()?;
    let after = rest.get(1..)?;
    let (mut name, after) = match first {
        'B' => ("byte".to_owned(), after),
        'C' => ("char".to_owned(), after),
        'D' => ("double".to_owned(), after),
        'F' => ("float".to_owned(), after),
        'I' => ("int".to_owned(), after),
        'J' => ("long".to_owned(), after),
        'S' => ("short".to_owned(), after),
        'Z' => ("boolean".to_owned(), after),
        'V' => ("void".to_owned(), after),
        'L' => {
            let (name, after) = after.split_once(';')?;
            let name = name.replace('/', ".");
            let short = name.strip_prefix("java.lang.").filter(|short| !short.contains('.'));
            (short.map_or_else(|| name.clone(), str::to_owned), after)
        }
        _ => return None,
    };
    // A damaged descriptor can open any number of arrays.
    (0..dimensions.min(255)).for_each(|_| name.push_str("[]"));
    Some((name, after))
}

/// The parameters of a method descriptor, and what it returns.
fn signature(descriptor: &str) -> Option<(Vec<String>, String)> {
    let mut rest = descriptor.strip_prefix('(')?;
    let mut parameters = Vec::new();
    loop {
        if let Some(after) = rest.strip_prefix(')') {
            return Some((parameters, type_name(after)?.0));
        }
        let (name, after) = type_name(rest)?;
        parameters.push(name);
        rest = after;
    }
}

pub(crate) fn method_name(class: &str, name: &str, descriptor: &str) -> Option<String> {
    let (parameters, _) = signature(descriptor)?;
    Some(format!("{class}.{name}({})", parameters.join(",")))
}

fn wide(name: &str) -> bool {
    name == "long" || name == "double"
}

fn plain(class: Work, pops: u16, pushes: u16, wide: bool) -> Act {
    Act::Plain { class, pops, pushes, wide }
}

const NAMES: [&str; 202] = [
    "nop",
    "aconst_null",
    "iconst_m1",
    "iconst_0",
    "iconst_1",
    "iconst_2",
    "iconst_3",
    "iconst_4",
    "iconst_5",
    "lconst_0",
    "lconst_1",
    "fconst_0",
    "fconst_1",
    "fconst_2",
    "dconst_0",
    "dconst_1",
    "bipush",
    "sipush",
    "ldc",
    "ldc_w",
    "ldc2_w",
    "iload",
    "lload",
    "fload",
    "dload",
    "aload",
    "iload_0",
    "iload_1",
    "iload_2",
    "iload_3",
    "lload_0",
    "lload_1",
    "lload_2",
    "lload_3",
    "fload_0",
    "fload_1",
    "fload_2",
    "fload_3",
    "dload_0",
    "dload_1",
    "dload_2",
    "dload_3",
    "aload_0",
    "aload_1",
    "aload_2",
    "aload_3",
    "iaload",
    "laload",
    "faload",
    "daload",
    "aaload",
    "baload",
    "caload",
    "saload",
    "istore",
    "lstore",
    "fstore",
    "dstore",
    "astore",
    "istore_0",
    "istore_1",
    "istore_2",
    "istore_3",
    "lstore_0",
    "lstore_1",
    "lstore_2",
    "lstore_3",
    "fstore_0",
    "fstore_1",
    "fstore_2",
    "fstore_3",
    "dstore_0",
    "dstore_1",
    "dstore_2",
    "dstore_3",
    "astore_0",
    "astore_1",
    "astore_2",
    "astore_3",
    "iastore",
    "lastore",
    "fastore",
    "dastore",
    "aastore",
    "bastore",
    "castore",
    "sastore",
    "pop",
    "pop2",
    "dup",
    "dup_x1",
    "dup_x2",
    "dup2",
    "dup2_x1",
    "dup2_x2",
    "swap",
    "iadd",
    "ladd",
    "fadd",
    "dadd",
    "isub",
    "lsub",
    "fsub",
    "dsub",
    "imul",
    "lmul",
    "fmul",
    "dmul",
    "idiv",
    "ldiv",
    "fdiv",
    "ddiv",
    "irem",
    "lrem",
    "frem",
    "drem",
    "ineg",
    "lneg",
    "fneg",
    "dneg",
    "ishl",
    "lshl",
    "ishr",
    "lshr",
    "iushr",
    "lushr",
    "iand",
    "land",
    "ior",
    "lor",
    "ixor",
    "lxor",
    "iinc",
    "i2l",
    "i2f",
    "i2d",
    "l2i",
    "l2f",
    "l2d",
    "f2i",
    "f2l",
    "f2d",
    "d2i",
    "d2l",
    "d2f",
    "i2b",
    "i2c",
    "i2s",
    "lcmp",
    "fcmpl",
    "fcmpg",
    "dcmpl",
    "dcmpg",
    "ifeq",
    "ifne",
    "iflt",
    "ifge",
    "ifgt",
    "ifle",
    "if_icmpeq",
    "if_icmpne",
    "if_icmplt",
    "if_icmpge",
    "if_icmpgt",
    "if_icmple",
    "if_acmpeq",
    "if_acmpne",
    "goto",
    "jsr",
    "ret",
    "tableswitch",
    "lookupswitch",
    "ireturn",
    "lreturn",
    "freturn",
    "dreturn",
    "areturn",
    "return",
    "getstatic",
    "putstatic",
    "getfield",
    "putfield",
    "invokevirtual",
    "invokespecial",
    "invokestatic",
    "invokeinterface",
    "invokedynamic",
    "new",
    "newarray",
    "anewarray",
    "arraylength",
    "athrow",
    "checkcast",
    "instanceof",
    "monitorenter",
    "monitorexit",
    "wide",
    "multianewarray",
    "ifnull",
    "ifnonnull",
    "goto_w",
    "jsr_w",
];

fn decode(
    class: &ClassFile<'_>,
    hierarchy: &Hierarchy<'_>,
    body: &Code<'_>,
    start: u64,
    managed: &mut Managed,
) -> Option<Vec<Op>> {
    let code = body.bytes;
    let mut reader = Reader(code);
    let mut ops = Vec::new();
    while !reader.0.is_empty() {
        let at = code.len() - reader.0.len();
        let mut opcode = reader.u8()?;
        let widened = opcode == 196;
        if widened {
            opcode = reader.u8()?;
        }
        let name = NAMES.get(usize::from(opcode))?;
        let target = |offset: i64| start.wrapping_add_signed(at as i64 + offset);
        let mut operand = None;
        let act = match opcode {
            0 | 194 | 195 => {
                if opcode == 0 {
                    Act::Nothing
                } else {
                    plain(Work::Other, 1, 0, false)
                }
            }
            1..=15 => {
                let value = match opcode {
                    2..=8 => Some(i64::from(opcode) - 3),
                    9 | 10 => Some(i64::from(opcode) - 9),
                    _ => None,
                };
                if opcode == 1 {
                    operand = Some("null".to_owned());
                }
                Act::Constant { value, wide: matches!(opcode, 9 | 10 | 14 | 15) }
            }
            16 | 17 => {
                let value = if opcode == 16 {
                    i64::from(reader.u8()?.cast_signed())
                } else {
                    i64::from(reader.u16()?.cast_signed())
                };
                operand = Some(value.to_string());
                Act::Constant { value: Some(value), wide: false }
            }
            18..=20 => {
                let index = if opcode == 18 { u16::from(reader.u8()?) } else { reader.u16()? };
                let (value, text) = match class.pool.get(usize::from(index))? {
                    &Constant::Int(value) => (Some(i64::from(value)), value.to_string()),
                    &Constant::Long(value) => (Some(value), value.to_string()),
                    &Constant::Float(value) => (None, value.to_string()),
                    &Constant::Double(value) => (None, value.to_string()),
                    &Constant::String(text) => (None, format!("{:?}", class.text(text)?)),
                    Constant::Class(_) => (None, format!("{}.class", class.class(index)?)),
                    _ => (None, "constant".to_owned()),
                };
                operand = Some(text);
                Act::Constant { value, wide: opcode == 20 }
            }
            21..=45 => {
                let (kind, local) = if opcode <= 25 {
                    let local = if widened { u32::from(reader.u16()?) } else { u32::from(reader.u8()?) };
                    operand = Some(local.to_string());
                    (opcode - 21, local)
                } else {
                    ((opcode - 26) / 4, u32::from((opcode - 26) % 4))
                };
                Act::Load { local, wide: kind == 1 || kind == 3 }
            }
            46..=53 => {
                let (size, wide) = element(opcode - 46);
                Act::Element { write: false, size, wide }
            }
            54..=78 => {
                let local = if opcode <= 58 {
                    let local = if widened { u32::from(reader.u16()?) } else { u32::from(reader.u8()?) };
                    operand = Some(local.to_string());
                    local
                } else {
                    u32::from((opcode - 59) % 4)
                };
                Act::Store { local }
            }
            79..=86 => {
                let (size, wide) = element(opcode - 79);
                Act::Element { write: true, size, wide }
            }
            87 => Act::Pop { slots: 1 },
            88 => Act::Pop { slots: 2 },
            89..=91 => Act::Duplicate { slots: 1, below: opcode - 89 },
            92..=94 => Act::Duplicate { slots: 2, below: opcode - 92 },
            95 => Act::Swap,
            96..=115 => {
                let kind = (opcode - 96) % 4;
                let float = kind >= 2;
                let work = match (opcode - 96) / 4 {
                    0 | 1 => {
                        if float {
                            Work::FloatAdd
                        } else {
                            Work::IntAdd
                        }
                    }
                    2 => {
                        if float {
                            Work::FloatMul
                        } else {
                            Work::IntMul
                        }
                    }
                    _ => {
                        if float {
                            Work::FloatDiv
                        } else {
                            Work::IntDiv
                        }
                    }
                };
                plain(work, 2, 1, kind == 1 || kind == 3)
            }
            116..=119 => {
                let kind = opcode - 116;
                plain(if kind >= 2 { Work::Logic } else { Work::IntAdd }, 1, 1, kind == 1 || kind == 3)
            }
            120..=131 => {
                let work = if opcode <= 125 { Work::Shift } else { Work::Logic };
                plain(work, 2, 1, opcode % 2 == 1)
            }
            132 => {
                let (local, by) = if widened {
                    (u32::from(reader.u16()?), i64::from(reader.u16()?.cast_signed()))
                } else {
                    (u32::from(reader.u8()?), i64::from(reader.u8()?.cast_signed()))
                };
                operand = Some(format!("{local} {by}"));
                Act::Increment { local, by }
            }
            133..=147 => plain(Work::Convert, 1, 1, matches!(opcode, 133 | 135 | 140 | 141 | 143)),
            148..=152 => plain(Work::Compare, 2, 1, false),
            153..=166 | 198 | 199 => {
                let to = target(i64::from(reader.u16()?.cast_signed()));
                let relation = match opcode {
                    153 | 159 | 165 | 198 => Relation::Equal,
                    154 | 160 | 166 | 199 => Relation::NotEqual,
                    155 | 161 => Relation::Less,
                    156 | 162 => Relation::GreaterOrEqual,
                    157 | 163 => Relation::Greater,
                    _ => Relation::LessOrEqual,
                };
                Act::Branch { to, relation, pops: if (159..=166).contains(&opcode) { 2 } else { 1 } }
            }
            167 => Act::Jump(target(i64::from(reader.u16()?.cast_signed()))),
            200 => Act::Jump(target(i64::from(reader.u32()?.cast_signed()))),
            // Subroutines, which no compiler has made since Java 6.
            168 | 201 => return None,
            169 => return None,
            170 | 171 => {
                // The numbers start where the offset in the method divides by 4.
                reader.bytes((4 - (at + 1) % 4) % 4)?;
                let default = target(i64::from(reader.u32()?.cast_signed()));
                let mut to = Vec::new();
                if opcode == 170 {
                    let low = reader.u32()?.cast_signed();
                    let high = reader.u32()?.cast_signed();
                    for _ in low..=high {
                        to.push(target(i64::from(reader.u32()?.cast_signed())));
                    }
                } else {
                    for _ in 0..reader.u32()? {
                        reader.u32()?;
                        to.push(target(i64::from(reader.u32()?.cast_signed())));
                    }
                }
                to.push(default);
                to.sort_unstable();
                to.dedup();
                Act::Switch(to)
            }
            172..=177 => Act::Return { pops: u16::from(opcode != 177) },
            178..=181 => {
                let (of_class, field, descriptor) = class.member(reader.u16()?)?;
                let full =
                    hierarchy.declared(&of_class, field, |one, name| one.fields.iter().any(|(field, _)| field == name));
                let address = managed.field_address(&full);
                let wide = wide(&type_name(descriptor)?.0);
                operand = Some(full);
                Act::Field { address, object: opcode >= 180, write: opcode % 2 == 1, wide }
            }
            182..=185 => {
                let (of_class, method, descriptor) = class.member(reader.u16()?)?;
                if opcode == 185 {
                    reader.u16()?;
                }
                let (parameters, returns) = signature(descriptor)?;
                let signature = format!("{method}({})", parameters.join(","));
                let full = hierarchy.declared(&of_class, &signature, |one, signature| {
                    let own = format!("{}.{signature}", one.name);
                    one.methods.iter().any(|method| method.name == own)
                });
                let target = managed.name(&full);
                operand = Some(full);
                Act::Call {
                    target: Some(target),
                    pops: u16::try_from(parameters.len()).ok()?.checked_add(u16::from(opcode != 184))?,
                    pushes: u16::from(returns != "void"),
                    wide: wide(&returns),
                }
            }
            186 => {
                let index = reader.u16()?;
                reader.u16()?;
                let &Constant::Dynamic(bootstrap, name_and_type) = class.pool.get(usize::from(index))? else {
                    return None;
                };
                let (name, descriptor) = class.name_and_type(name_and_type)?;
                let (parameters, returns) = signature(descriptor)?;
                let pops = u16::try_from(parameters.len()).ok()?;
                match lambda(class, bootstrap) {
                    Some(full) => {
                        let address = managed.name(&full);
                        operand = Some(full);
                        Act::MethodRef { address, pops }
                    }
                    None => {
                        let full = format!("dynamic {name}");
                        let target = managed.name(&full);
                        operand = Some(full);
                        Act::Call {
                            target: Some(target),
                            pops,
                            pushes: u16::from(returns != "void"),
                            wide: wide(&returns),
                        }
                    }
                }
            }
            187..=189 | 197 => {
                let (made, pops) = match opcode {
                    187 => (class.class(reader.u16()?)?, 0),
                    188 => {
                        const OF: [&str; 8] = ["boolean", "char", "float", "double", "byte", "short", "int", "long"];
                        (format!("{}[]", OF.get(usize::from(reader.u8()?.checked_sub(4)?))?), 1)
                    }
                    189 => (format!("{}[]", class.class(reader.u16()?)?), 1),
                    _ => (class.class(reader.u16()?)?, u16::from(reader.u8()?)),
                };
                let target = managed.name(&format!("new {made}"));
                operand = Some(made);
                Act::Call { target: Some(target), pops, pushes: 1, wide: false }
            }
            190 => plain(Work::Move, 1, 1, false),
            191 => Act::Throw,
            192 | 193 => {
                operand = Some(class.class(reader.u16()?)?);
                plain(if opcode == 192 { Work::Move } else { Work::Compare }, 1, 1, false)
            }
            _ => return None,
        };
        let end = code.len() - reader.0.len();
        if let Act::Load { local, .. } | Act::Store { local } | Act::Increment { local, .. } = act {
            // A variable that is stored for the first time has its name from the next instruction on.
            let seen = if matches!(act, Act::Store { .. }) { end } else { at };
            let named = body.locals.iter().find(|one| one.slot == local && (one.from..one.to).contains(&seen));
            if let Some(named) = named {
                operand = Some(match act {
                    Act::Increment { by, .. } => format!("{} {by}", named.name),
                    _ => named.name.clone(),
                });
            }
        }
        let len = (end - at) as u32;
        ops.push(Op { address: start + at as u64, len, name, operand: operand.map(String::into_boxed_str), act });
    }
    Some(ops)
}

/// The size of an array element by the place of its opcode among the eight, and whether it takes two slots.
fn element(kind: u8) -> (u16, bool) {
    match kind {
        1 | 3 => (8, true),
        4 => (4, false),
        5 => (1, false),
        6 | 7 => (2, false),
        _ => (4, false),
    }
}

/// The method that a lambda or a method reference stands for.
fn lambda(class: &ClassFile<'_>, bootstrap: u16) -> Option<String> {
    let (_, arguments) = class.bootstraps.get(usize::from(bootstrap))?;
    let &Constant::Handle(member) = class.pool.get(usize::from(*arguments.get(1)?))? else { return None };
    let (of_class, method, descriptor) = class.member(member)?;
    method_name(&of_class, method, descriptor)
}
