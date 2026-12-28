//! Samples of a JVM, from what `jfr print --json --events jdk.ExecutionSample` writes: the method and the offset in
//! its bytecode for each frame of a stack.

use std::collections::{BTreeMap, HashMap};

use serde::Deserialize;

use crate::load::class::method_name;
use crate::model::{Arch, Function, Image};
use crate::run::calls::Paths;
use crate::run::profile::Samples;
use crate::run::unwind::{At, Path};

/// What stands for all code that is not of the build.
const OUTSIDE: &str = "java";

#[derive(Deserialize)]
struct Output {
    recording: Recording,
}

#[derive(Deserialize)]
struct Recording {
    events: Vec<Event>,
}

#[derive(Deserialize)]
struct Event {
    values: Values,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Values {
    stack_trace: Option<Stack>,
}

#[derive(Deserialize)]
struct Stack {
    truncated: bool,
    frames: Vec<Frame>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Frame {
    method: Method,
    /// Below 0 in native code.
    bytecode_index: i64,
}

#[derive(Deserialize)]
struct Method {
    #[serde(rename = "type")]
    of: Type,
    name: String,
    descriptor: String,
}

#[derive(Deserialize)]
struct Type {
    name: String,
}

/// The samples of the build `image`, by address and as paths of calls. `None`: the text is not of that command.
#[must_use]
pub fn read(json: &[u8], image: &Image) -> Option<(Samples, Paths)> {
    if image.arch != Arch::Jvm {
        return None;
    }
    let output: Output = serde_json::from_slice(json).ok()?;
    let own: HashMap<&str, &Function> =
        image.functions.iter().filter_map(|function| Some((function.name.as_deref()?, function))).collect();
    let modules = ["build".to_owned(), OUTSIDE.to_owned()];
    let (mut samples, mut paths) = (Samples::default(), Paths::default());
    // Each method from outside is at its own place.
    let mut others: BTreeMap<String, u64> = BTreeMap::new();
    for stack in output.recording.events.into_iter().filter_map(|event| event.values.stack_trace) {
        let mut places = Vec::new();
        for frame in &stack.frames {
            let class = frame.method.of.name.replace('/', ".");
            let Some(name) = method_name(&class, &frame.method.name, &frame.method.descriptor) else { continue };
            let index = u64::try_from(frame.bytecode_index).unwrap_or(0);
            places.push(match own.get(name.as_str()) {
                Some(function) => {
                    let offset = function.address + index.min(function.size.saturating_sub(1));
                    At { module: 0, offset }
                }
                None => {
                    let next = others.len() as u64;
                    At { module: 1, offset: *others.entry(name).or_insert(next) }
                }
            });
        }
        match places.first() {
            Some(&At { module: 0, offset }) => *samples.at.entry(offset).or_default() += 1,
            Some(_) => *samples.elsewhere.entry(OUTSIDE.to_owned()).or_default() += 1,
            None => continue,
        }
        paths.add(&Path { places, whole: !stack.truncated, beyond: None }, Some(0), 0, &modules);
    }
    for (name, offset) in &others {
        paths.name_place(OUTSIDE, *offset, name);
    }
    Some((samples, paths))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_in_the_build_and_outside_of_it() {
        let method = |name: &str| Function { address: 0x1000, size: 0x20, name: Some(name.to_owned()) };
        let image = Image { arch: Arch::Jvm, functions: vec![method("a.B.f(int)")], ..Image::default() };
        let frame = |class: &str, name: &str, at: u32| {
            format!(
                r#"{{"method":{{"type":{{"name":"{class}"}},"name":"{name}","descriptor":"(I)V"}},"bytecodeIndex":{at}}}"#
            )
        };
        let event = |frames: &[String]| {
            format!(r#"{{"values":{{"stackTrace":{{"truncated":false,"frames":[{}]}}}}}}"#, frames.join(","))
        };
        let inside = event(&[frame("a/B", "f", 5)]);
        let below = event(&[frame("x/Y", "g", 1), frame("a/B", "f", 7)]);
        let json = format!(r#"{{"recording":{{"events":[{inside},{below}]}}}}"#);
        let (samples, paths) = read(json.as_bytes(), &image).unwrap();
        assert_eq!(samples.at, [(0x1005, 1)].into());
        assert_eq!(samples.elsewhere, [("java".to_owned(), 1)].into());
        assert_eq!(paths.stopped_in(), [("java".to_owned())].into());
        assert!(read(b"{}", &image).is_none());
    }
}
