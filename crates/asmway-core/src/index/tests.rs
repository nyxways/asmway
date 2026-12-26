use iced_x86::IcedError;
use iced_x86::code_asm::{CodeAssembler, dword_ptr, eax, ecx, edi, qword_ptr, r8, rax, rbx, rcx, rdx};

use super::*;
use crate::model::{Frame, Function, LineRange, Segment, Variable};
use crate::types::{Global, Type, TypeKind, Types};

const CODE: u64 = 0x40_1000;
const DATA: u64 = 0x40_9000;
/// Where the import table is.
const SLOT: u64 = 0x40_9800;

type Body<'a> = &'a dyn Fn(&mut CodeAssembler) -> Result<(), IcedError>;

/// Functions of 0x40 bytes each, one after the other, and 0x1000 bytes of data.
fn image(functions: &[(&str, Body<'_>)]) -> Image {
    let mut code = Vec::new();
    let mut image = Image::default();
    for (at, (name, body)) in functions.iter().enumerate() {
        let address = CODE + at as u64 * 0x40;
        let mut assembler = CodeAssembler::new(64).unwrap();
        body(&mut assembler).unwrap();
        code.extend(assembler.assemble(address).unwrap());
        let size = CODE + code.len() as u64 - address;
        code.resize((at + 1) * 0x40, 0xcc);
        let name = Some((*name).to_owned()).filter(|name| !name.is_empty());
        image.names.extend(name.clone().map(|name| (address, name)));
        image.functions.push(Function { address, size, name });
    }
    image.segments = vec![
        Segment { address: CODE, bytes: code, executable: true, writable: false },
        Segment { address: DATA, bytes: vec![0; 0x1000], executable: false, writable: true },
    ];
    image
}

/// `call [rip+slot]` at the address, as compilers write it.
fn call_slot(a: &mut CodeAssembler, at: u64) -> Result<(), IcedError> {
    let [w, x, y, z] = i32::try_from(SLOT - (at + 6)).unwrap().to_le_bytes();
    a.db(&[0xff, 0x15, w, x, y, z])
}

fn function(at: u64) -> u64 {
    CODE + at * 0x40
}

/// `main` calls `parse` twice and `free` through the import table, `parse` ends in a jump to `read`, and `table` holds the
/// addresses of `read` and of `count`.
pub(crate) fn program() -> Image {
    let mut image = image(&[
        ("app::main", &|a| {
            a.call(function(1))?;
            a.call(function(1))?;
            call_slot(a, CODE + 10)?;
            a.ret()
        }),
        ("app::parse", &|a| {
            a.lea(rcx, qword_ptr(DATA))?;
            a.call(qword_ptr(rcx + rax * 8))?;
            a.mov(qword_ptr(DATA + 0x48), rdx)?;
            a.jmp(function(2))
        }),
        ("app::read", &|a| {
            a.inc(qword_ptr(DATA + 0x40))?;
            a.mov(eax, dword_ptr(DATA + 0x100))?;
            a.ret()
        }),
    ]);
    image.names.insert(SLOT, "free".to_owned());
    image.variables = vec![
        Variable { address: DATA, size: Some(16), name: "app::table".to_owned() },
        Variable { address: DATA + 0x40, size: Some(16), name: "app::count".to_owned() },
    ];
    image.pointers = vec![DATA, DATA + 8];
    let data = &mut image.segments[1].bytes;
    data[..8].copy_from_slice(&function(2).to_le_bytes());
    data[8..16].copy_from_slice(&(DATA + 0x40).to_le_bytes());
    image
}

fn refs(index: &Index<'_>, text: &str) -> String {
    references(index, &index.seek(text).unwrap(), &[], None)
}

fn limits(up: Option<u32>, down: Option<u32>) -> Limits {
    Limits { up, down, rows: 100 }
}

fn trees(index: &Index<'_>, text: &str, limits: Limits) -> String {
    tree(index, &index.trees(&index.seek(text).unwrap().symbols, limits))
}

#[test]
fn uses_of_functions_and_variables() {
    let image = program();
    let lines = Lines::default();
    let index = Index::new(vec![Source { name: "app.exe", image: &image, lines: &lines }]);
    assert_eq!(
        refs(&index, "read"),
        "app::read: 2 references\ncall     app::parse+0x13\naddress  app::table\n\
         1 call has a target that is not known and may be to it\n"
    );
    assert_eq!(
        refs(&index, "count"),
        "app::count: 3 references\nwrite +0x8  app::parse+0xb\nupdate      app::read\naddress     app::table+0x8\n"
    );
    assert_eq!(refs(&index, "count+0x8"), "app::count+0x8: 1 reference\nwrite  app::parse+0xb\n");
    assert_eq!(refs(&index, "count@8"), refs(&index, "count+0x8"));
    assert_eq!(refs(&index, "table"), "app::table: 1 reference\naddress  app::parse\n");
    assert_eq!(refs(&index, "free"), "free: 1 reference\ncall  app::main+0xa\n");
    // Data without a name, and the address of something that has one.
    assert_eq!(refs(&index, "0x409100"), "0x409100: 1 reference\nread  app::read+0x8\n");
    assert_eq!(refs(&index, "0x409040"), refs(&index, "count"));
}

#[test]
fn what_a_text_names() {
    let image = image(&[("a::parse", &|a| a.ret()), ("a::parse_header", &|a| a.ret()), ("", &|a| a.ret())]);
    let lines = Lines::default();
    let index = Index::new(vec![Source { name: "app.exe", image: &image, lines: &lines }]);
    let name = |text: &str| index.seek(text).map(|sought| index.symbols[sought.symbols[0]].name.clone());
    assert_eq!(name("parse"), Ok("a::parse".to_owned()));
    assert_eq!(name("header"), Ok("a::parse_header".to_owned()));
    assert_eq!(name("0x401080"), Ok("0x401080".to_owned()));
    let several = "2 names have pars in them, give the whole name of one\n  a::parse\n  a::parse_header";
    assert_eq!(name("pars"), Err(several.to_owned()));
    assert_eq!(name("nobody"), Err("nothing has nobody in its name".to_owned()));
    assert_eq!(name("nobody+0x8"), Err("nothing has nobody in its name".to_owned()));
    assert_eq!(name("0x10"), Err("0x10 is not in the file".to_owned()));
    let found = |text: &str| index.find(text).into_iter().map(|at| index.symbols[at].name.as_str()).collect::<Vec<_>>();
    assert_eq!(found("PARSE"), ["a::parse", "a::parse_header"]);
    assert_eq!(found("a::*e"), ["a::parse"]);
}

#[test]
fn callers_and_callees() {
    let image = program();
    let lines = Lines::default();
    let index = Index::new(vec![Source { name: "app.exe", image: &image, lines: &lines }]);
    assert_eq!(
        trees(&index, "parse", limits(Some(1), Some(1))),
        "app::parse\ncalled by\n  app::main  2 calls\ncalls\n  app::read\n  1 call to a target that is not known\n"
    );
    assert_eq!(
        trees(&index, "main", limits(None, Some(2))),
        "app::main\ncalls\n  app::parse  2 calls\n    app::read\n    1 call to a target that is not known\n  free  outside\n"
    );
    assert_eq!(trees(&index, "main", limits(Some(3), None)), "app::main\ncalled by nothing known\n");
    let cut = trees(&index, "main", Limits { rows: 1, ..limits(None, Some(2)) });
    assert!(cut.ends_with("  app::parse  2 calls\nthere is more; a smaller number of steps shows less\n"), "{cut}");
    let chart = tree_chart(&index, &index.trees(&index.seek("parse").unwrap().symbols, limits(Some(1), Some(1))));
    assert_eq!(
        chart,
        "flowchart LR\n  n0([\"app::parse\"])\n  n1[\"app::main\"]\n  n2[\"?\"]\n  n3[\"app::read\"]\n\
         \x20 n1 -->|2| n0\n  n0 --> n2\n  n0 --> n3\n"
    );
    assert_eq!(
        calls(&index),
        "app::main -> app::parse  2 calls\napp::main -> free\napp::parse -> ?\napp::parse -> app::read\n"
    );
}

#[test]
fn a_function_that_calls_itself_ends() {
    let image = image(&[
        ("a", &|a| {
            a.call(function(0))?;
            a.call(function(1))?;
            a.ret()
        }),
        ("b", &|a| {
            a.call(function(0))?;
            a.ret()
        }),
    ]);
    let lines = Lines::default();
    let index = Index::new(vec![Source { name: "app.exe", image: &image, lines: &lines }]);
    assert_eq!(trees(&index, "a", limits(None, Some(9))), "a\ncalls\n  a  itself\n  b\n    a  see above\n");
}

#[test]
fn a_way_from_one_function_to_another() {
    let image = program();
    let lines = Lines::default();
    let index = Index::new(vec![Source { name: "app.exe", image: &image, lines: &lines }]);
    let way = |from: &str, to: &str| {
        path(&index, &index.path(&index.seek(from).unwrap().symbols, &index.seek(to).unwrap().symbols))
    };
    assert_eq!(way("main", "read"), "app::main\ncalls app::parse  at +0x0\ncalls app::read   at +0x13\n");
    assert_eq!(way("parse", "main"), "no known calls lead there\n1 call on the way to a target that is not known\n");
    assert_eq!(way("read", "main"), "no known calls lead there\n");
}

#[test]
fn calls_go_from_one_file_into_another() {
    let mut caller = image(&[
        ("main", &|a| {
            a.call(DATA + 0x10)?;
            call_slot(a, CODE + 5)?;
            a.ret()
        }),
        ("helper", &|a| a.ret()),
    ]);
    caller.names.insert(DATA + 0x10, "_RNvC3low5parse".to_owned());
    caller.names.insert(SLOT, "__imp__RNvC3low5parse".to_owned());
    let library = image(&[
        ("_RNvC3low5parse", &|a| {
            a.call(function(1))?;
            a.ret()
        }),
        ("helper", &|a| a.ret()),
    ]);
    let (one, two) = (Lines::default(), Lines::default());
    let sources = [("out/app.rlib", &caller, &one), ("out/low.rlib", &library, &two)];
    let index = Index::new(sources.map(|(name, image, lines)| Source { name, image, lines }).to_vec());
    assert_eq!(refs(&index, "parse"), "low::parse: 2 references\ncall  main      app.rlib\ncall  main+0x5  app.rlib\n");
    // Each file has a function of this name for itself.
    assert_eq!(
        trees(&index, "helper", limits(Some(1), None)),
        "helper  0x401040\ncalled by nothing known\nhelper  0x401040\ncalled by\n  low::parse\n"
    );
    assert!(index.seek("0x401000").is_err());
}

#[test]
fn one_function_in_several_objects_is_one() {
    let raw = "_RNvC3low5parse";
    let (one, two) = (image(&[(raw, &|a| a.ret())]), image(&[(raw, &|a| a.ret())]));
    let lines = Lines::default();
    let index = Index::new([&one, &two].map(|image| Source { name: "x", image, lines: &lines }).to_vec());
    assert_eq!(index.symbols.len(), 1);
    assert_eq!(index.symbols[0].at.len(), 2);
}

#[test]
fn code_that_only_the_unwinder_reaches() {
    let image = image(&[
        ("a", &|a| {
            a.ret()?;
            a.nop()?;
            a.call(function(1))?;
            a.jmp(function(0))
        }),
        ("b", &|a| {
            // Tables: a byte that is no instruction, and a call to the middle of a function.
            a.ret()?;
            a.db(&[0xe8, 0, 0, 0, 0, 0x06])
        }),
    ]);
    let lines = Lines::default();
    let index = Index::new(vec![Source { name: "app.exe", image: &image, lines: &lines }]);
    assert_eq!(refs(&index, "b"), "b: 1 reference\ncall  a+0x2\n");
    assert_eq!(refs(&index, "a"), "a: 0 references\n");
}

#[test]
fn a_constant_is_an_address_only_where_that_is_known() {
    let code: Body<'_> = &|a| {
        a.mov(rbx, function(1))?;
        a.mov(r8, function(1) + 1)?;
        a.mov(edi, 7)?;
        a.ret()
    };
    let mut image = image(&[("a", code), ("b", &|a| a.ret())]);
    let lines = Lines::default();
    let of = |image: &Image| refs(&Index::new(vec![Source { name: "x", image, lines: &lines }]), "b");
    // Something starts there, and no small number is as high as this program.
    assert_eq!(of(&image), "b: 1 reference\naddress  a\n");
    // The file says that an address is in the second one.
    image.functions[1].size = 4;
    image.pointers = vec![CODE + 12];
    assert_eq!(of(&image), "b: 2 references\naddress       a\naddress +0x1  a+0xa\n");
    // Loaded anywhere: a number is a number.
    image.pointers.clear();
    for segment in &mut image.segments {
        segment.address -= CODE - 0x1000;
    }
    for function in &mut image.functions {
        function.address -= CODE - 0x1000;
    }
    image.names.clear();
    assert_eq!(of(&image), "b: 0 references\n");
}

/// `parse` was inlined into `main` at line 7, and `push` of the library into that at line 3.
fn with_lines() -> (Image, Lines) {
    let image = image(&[("app::main", &|a| {
        a.mov(qword_ptr(DATA), rax)?;
        a.mov(ecx, 1)?;
        a.ret()
    })]);
    let frame = |file, line, function| Frame { file: Some(file), line, function: Some(function) };
    let ranges = vec![
        LineRange { address: CODE, end: CODE + 10, frames: vec![frame(1, 90, 2), frame(0, 3, 1), frame(0, 7, 0)] },
        LineRange { address: CODE + 10, end: CODE + 15, frames: vec![frame(0, 4, 1), frame(0, 7, 0)] },
        LineRange { address: CODE + 15, end: CODE + 16, frames: vec![frame(0, 8, 0)] },
    ];
    let files = vec!["src\\main.rs".to_owned(), "/rustc/0123/library/alloc/src/vec.rs".to_owned()];
    let functions = ["app::main", "app::parse", "alloc::push"].map(str::to_owned).to_vec();
    (image, Lines { ranges, files, functions })
}

#[test]
fn inlined_functions_and_source_lines() {
    let (mut image, lines) = with_lines();
    image.variables = vec![Variable { address: DATA, size: Some(8), name: "app::LAST".to_owned() }];
    let index = Index::new(vec![Source { name: "app.exe", image: &image, lines: &lines }]);
    assert_eq!(refs(&index, "parse"), "app::parse: 1 reference\ninlined  app::main  src/main.rs:7\n");
    // The line of the user that led to the code of the library.
    assert_eq!(refs(&index, "LAST"), "app::LAST: 1 reference\nwrite  app::main  src/main.rs:3\n");
    let symbols = |text| index.seek(text).unwrap().symbols;
    assert_eq!(
        definitions(&index, &symbols("main"), &[], None),
        "function  0x401000  16 bytes  app::main  src/main.rs:7\n"
    );
    assert_eq!(
        definitions(&index, &symbols("parse"), &[], None).split_whitespace().collect::<Vec<_>>(),
        ["inlined", "app::parse"]
    );
    assert_eq!(trees(&index, "parse", limits(Some(1), None)), "app::parse\ncalled by\n  app::main  inlined\n");
}

#[test]
fn json_has_the_same_answers() {
    let image = program();
    let lines = Lines::default();
    let index = Index::new(vec![Source { name: "app.exe", image: &image, lines: &lines }]);
    let read = |text: &str| serde_json::from_str::<serde_json::Value>(text).unwrap();
    let sought = index.seek("count").unwrap();
    let value = read(&references_json(&index, &sought, &[]));
    assert_eq!((&value["format"], &value["name"]), (&1.into(), &"app::count".into()));
    assert_eq!(value["references"][0]["kind"], "write");
    assert_eq!((&value["references"][0]["from"], &value["references"][0]["offset"]), (&"app::parse".into(), &8.into()));
    let value = read(&definitions_json(&index, &sought.symbols, &[]));
    assert_eq!((&value["symbols"][0]["address"], &value["symbols"][0]["size"]), (&"0x409040".into(), &16.into()));
    let main = index.seek("main").unwrap().symbols;
    let value = read(&tree_json(&index, &index.trees(&main, limits(None, Some(1)))));
    let edge = &value["functions"][0]["calls"][0];
    assert_eq!((&edge["from"], &edge["to"], &edge["calls"]), (&"app::main".into(), &"app::parse".into(), &2.into()));
    let value = read(&path_json(&index, &index.path(&main, &index.seek("read").unwrap().symbols)));
    assert_eq!(value["path"][1]["to"], "app::read");
}

#[test]
fn a_limit_says_what_it_left_out() {
    let image = program();
    let index_lines = Lines::default();
    let index = Index::new(vec![Source { name: "app.exe", image: &image, lines: &index_lines }]);
    let text = references(&index, &index.seek("count").unwrap(), &[], Some(1));
    assert_eq!(text, "app::count: 3 references\nwrite +0x8  app::parse+0xb\n2 more; --all shows them\n");
}

#[test]
fn a_variable_has_its_type_and_declaration() {
    let image = program();
    let lines = Lines::default();
    let index = Index::new(vec![Source { name: "app.exe", image: &image, lines: &lines }]);
    let count = Type { name: "u64".to_owned(), size: Some(8), kind: TypeKind::Plain };
    let global = Global { of: Some(0), source: Some(("src/app.rs".to_owned(), 7)) };
    let types = [Types { list: vec![count], globals: [(DATA + 0x40, global)].into(), ..Types::default() }];
    let symbols = index.seek("app::count").unwrap().symbols;
    let text = definitions(&index, &symbols, &types, None);
    let cells: Vec<_> = text.split_whitespace().collect();
    assert_eq!(cells, ["variable", "0x409040", "16", "bytes", "app::count", "u64", "src/app.rs:7"]);
    let value: serde_json::Value = serde_json::from_str(&definitions_json(&index, &symbols, &types)).unwrap();
    let text = value.to_string();
    assert!(text.contains("\"type\":\"u64\"") && text.contains("\"line\":7"), "{text}");
}
