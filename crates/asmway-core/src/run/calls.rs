//! Who called the functions that took the time, and the time of a function with all that it calls.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use crate::model::{Image, Lines};
use crate::reasons::{is_users, normal};
use crate::run::profile::{function_of, shown};
use crate::run::stacks::{Builder, Stacks};
use crate::run::unwind::Path;

pub(super) const NO_FUNCTION: &str = "(no function)";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Place {
    /// An address of the image that is looked at.
    Code(u64),
    /// Another module, by its index in `Paths::modules`.
    Module(usize),
    /// A call in the module where the thread was stopped, by the offset from the start of the module.
    Inside(usize, u64),
    /// What called the next one is not known.
    Cut,
}

/// A place that was reached by the places above it.
#[derive(Debug, Clone)]
struct Node {
    place: Place,
    /// An earlier node.
    parent: Option<usize>,
    /// How often a thread was stopped right here.
    count: u64,
}

/// The paths of calls of one run, joined where they start the same.
#[derive(Debug, Clone, Default)]
pub struct Paths {
    nodes: Vec<Node>,
    known: HashMap<(Option<usize>, Place), usize>,
    modules: Vec<String>,
    /// The names of the functions at the places in other modules.
    functions: HashMap<(usize, u64), String>,
}

impl Paths {
    /// `own` is the module of the image, which wants to be at `base`; `modules` has the file name of each.
    pub fn add(&mut self, path: &Path, own: Option<usize>, base: u64, modules: &[String]) {
        let mut at = None;
        if !path.whole {
            at = Some(self.child(at, Place::Cut));
        }
        for place in path.places.iter().rev() {
            let place = if Some(place.module) == own {
                Place::Code(base.wrapping_add(place.offset))
            } else {
                Place::Module(self.module(modules.get(place.module).map_or("", String::as_str)))
            };
            // Calls inside another module are one step.
            let same = matches!(place, Place::Module(_))
                && at.and_then(|at| self.nodes.get(at)).is_some_and(|node| node.place == place);
            if !same {
                at = Some(self.child(at, place));
            }
        }
        if let Some(last) = path.places.first().map(|place| place.module).filter(|&module| Some(module) != own) {
            let module = self.module(modules.get(last).map_or("", String::as_str));
            let inside = path.places.iter().take_while(|place| place.module == last).count();
            for place in path.places.iter().take(inside).rev() {
                at = Some(self.child(at, Place::Inside(module, place.offset)));
            }
        }
        if let Some(node) = at.and_then(|at| self.nodes.get_mut(at)) {
            node.count += 1;
        }
    }

    /// The other modules that a thread was stopped in, by file name.
    #[must_use]
    pub fn stopped_in(&self) -> BTreeSet<String> {
        let inside = self.nodes.iter().filter_map(|node| match node.place {
            Place::Inside(module, _) => self.modules.get(module).cloned(),
            _ => None,
        });
        inside.collect()
    }

    /// Names the functions of the module `name`, whose file is `image`.
    pub fn name_functions(&mut self, name: &str, image: &Image) {
        for node in &self.nodes {
            let Place::Inside(module, offset) = node.place else { continue };
            if self.modules.get(module).is_none_or(|known| known != name) {
                continue;
            }
            let function = function_of(image, image.base.wrapping_add(offset));
            if let Some(function) = function.and_then(|index| image.functions.get(index)) {
                self.functions.entry((module, offset)).or_insert_with(|| shown(image, function));
            }
        }
    }

    /// Names the function at a place of the module `module`, where no file says it.
    pub(crate) fn name_place(&mut self, module: &str, offset: u64, name: &str) {
        let module = self.module(module);
        self.functions.entry((module, offset)).or_insert_with(|| name.to_owned());
    }

    /// Adds those of another run.
    pub fn merge(&mut self, other: &Self) {
        self.merge_times(other, 1);
    }

    /// Adds those of another run, `times` times over.
    pub(crate) fn merge_times(&mut self, other: &Self, times: u64) {
        // By index. A parent stands before its children.
        let mut placed: Vec<usize> = Vec::with_capacity(other.nodes.len());
        let modules: Vec<usize> = other.modules.iter().map(|name| self.module(name)).collect();
        let module_here = |module: usize| modules.get(module).copied().unwrap_or_default();
        for (&(module, offset), name) in &other.functions {
            self.functions.entry((module_here(module), offset)).or_insert_with(|| name.clone());
        }
        for node in &other.nodes {
            let place = match node.place {
                Place::Module(module) => Place::Module(module_here(module)),
                Place::Inside(module, offset) => Place::Inside(module_here(module), offset),
                place => place,
            };
            let parent = node.parent.and_then(|parent| placed.get(parent)).copied();
            let at = self.child(parent, place);
            if let Some(own) = self.nodes.get_mut(at) {
                own.count += node.count * times;
            }
            placed.push(at);
        }
    }

    fn child(&mut self, parent: Option<usize>, place: Place) -> usize {
        *self.known.entry((parent, place)).or_insert_with(|| {
            self.nodes.push(Node { place, parent, count: 0 });
            self.nodes.len() - 1
        })
    }

    fn module(&mut self, name: &str) -> usize {
        self.modules.iter().position(|known| known == name).unwrap_or_else(|| {
            self.modules.push(name.to_owned());
            self.modules.len() - 1
        })
    }
}

/// Who called: the nearest function of the user, and the one of a library that it did it through.
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Caller {
    /// `None`: the path is cut before it.
    pub name: Option<String>,
    pub through: Option<String>,
}

/// The samples of one function, or of another module.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Time {
    /// In its own code, with what was inlined into it. An inlined function has none.
    pub own: u64,
    /// With all that it calls. A sample in several calls of a recursive function counts once.
    pub total: u64,
    /// They add up to `total`, less the samples that nothing called.
    pub callers: BTreeMap<Caller, u64>,
    /// Not of a library.
    pub users: bool,
}

/// By the name for people.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Times {
    pub samples: u64,
    /// Samples whose path does not go back to the start of the thread.
    pub cut: u64,
    /// Inlined functions of the user too, when the lines are known.
    pub functions: BTreeMap<String, Time>,
    /// Only what was stopped in them.
    pub modules: BTreeMap<String, Time>,
    /// The samples of each other module by the function that the calls entered it with, where its name is known.
    pub entered: BTreeMap<String, BTreeMap<String, u64>>,
}

/// The names of a caller and of what it went through, by their indexes.
type CallerIndex = (Option<usize>, Option<usize>);

/// One function of a path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Step {
    name: usize,
    users: bool,
    inlined: bool,
}

/// Names, each once.
#[derive(Default)]
struct Names {
    list: Vec<String>,
    index: HashMap<String, usize>,
}

impl Names {
    fn of(&mut self, name: String) -> usize {
        *self.index.entry(name).or_insert_with_key(|name| {
            self.list.push(name.clone());
            self.list.len() - 1
        })
    }

    fn text(&self, index: usize) -> String {
        self.list.get(index).cloned().unwrap_or_default()
    }
}

/// What the functions at an address are called. The outermost first: the one that has the code, then those inlined there.
struct Finder<'a> {
    image: &'a Image,
    lines: &'a Lines,
    users: Vec<bool>,
    known: HashMap<u64, Vec<Step>>,
    names: Names,
}

impl<'a> Finder<'a> {
    fn new(image: &'a Image, lines: &'a Lines) -> Self {
        let users = lines.files.iter().map(|file| is_users(&normal(file))).collect();
        Self { image, lines, users, known: HashMap::new(), names: Names::default() }
    }

    fn steps(&mut self, address: u64) -> &[Step] {
        if !self.known.contains_key(&address) {
            let steps = self.find(address);
            self.known.insert(address, steps);
        }
        self.known.get(&address).map(Vec::as_slice).unwrap_or_default()
    }

    fn find(&mut self, address: u64) -> Vec<Step> {
        let function = function_of(self.image, address).and_then(|index| self.image.functions.get(index));
        let name = function.map_or_else(|| NO_FUNCTION.to_owned(), |function| shown(self.image, function));
        let mut frames = self.lines.at(address).iter().rev();
        let users = self.of_user(frames.next().and_then(|frame| frame.file), &name);
        let mut steps = vec![Step { name: self.names.of(name), users, inlined: false }];
        for frame in frames {
            let Some(name) = frame.function.and_then(|function| self.lines.functions.get(function)) else { continue };
            let name = self.image.renamed(name);
            let users = self.of_user(frame.file, &name);
            steps.push(Step { name: self.names.of(name), users, inlined: true });
        }
        steps
    }

    /// Where the file is not known, the name has to say it.
    fn of_user(&self, file: Option<usize>, name: &str) -> bool {
        match file.and_then(|file| self.users.get(file)) {
            Some(&users) => users,
            None => !["std::", "core::", "alloc::"]
                .iter()
                .any(|library| name.trim_start_matches(['<', '&']).starts_with(library)),
        }
    }
}

/// The paths by the names of the functions. As in `times`, inlined functions of libraries are left out.
#[must_use]
pub fn stacks(image: &Image, lines: &Lines, paths: &Paths) -> Stacks {
    let mut finder = Finder::new(image, lines);
    let mut out = Builder::default();
    // By the index in `paths`. A parent stands before its children.
    let mut placed: Vec<Option<usize>> = Vec::with_capacity(paths.nodes.len());
    for node in &paths.nodes {
        let mut at = node.parent.and_then(|parent| placed.get(parent)).copied().flatten();
        match node.place {
            Place::Cut => at = Some(out.node(at, None, node.count)),
            Place::Code(address) => {
                let steps = finder.steps(address).to_vec();
                for step in steps.iter().filter(|step| step.users || !step.inlined) {
                    let name = out.name(&finder.names.text(step.name), !step.users);
                    at = Some(out.node(at, Some(name), 0));
                }
                if let Some(at) = at {
                    out.time(at, node.count);
                }
            }
            // What it calls back was called by what called it.
            Place::Module(_) => {}
            Place::Inside(module, offset) => {
                let parent = node.parent.and_then(|parent| paths.nodes.get(parent));
                if !parent.is_some_and(|parent| matches!(parent.place, Place::Inside(..))) {
                    let name = out.name(paths.modules.get(module).map_or("", String::as_str), true);
                    at = Some(out.node(at, Some(name), 0));
                }
                if let Some(name) = paths.functions.get(&(module, offset)) {
                    let name = out.name(name, true);
                    at = Some(out.node(at, Some(name), 0));
                }
                if let Some(at) = at {
                    out.time(at, node.count);
                }
            }
        }
        placed.push(at);
    }
    out.finish()
}

#[must_use]
pub fn times(image: &Image, lines: &Lines, paths: &Paths) -> Times {
    let mut finder = Finder::new(image, lines);
    let mut out = Times::default();
    // By the indexes of the names, which are cheaper to compare than the names.
    let mut functions: HashMap<usize, (Time, HashMap<CallerIndex, u64>)> = HashMap::new();
    let mut last_seen: HashMap<usize, usize> = HashMap::new();
    let (mut places, mut steps) = (Vec::new(), Vec::new());
    for (index, node) in paths.nodes.iter().enumerate().filter(|(_, node)| node.count > 0) {
        out.samples += node.count;
        places.clear();
        places.extend(std::iter::successors(Some(node), |node| paths.nodes.get(node.parent?)).map(|node| node.place));
        let cut = places.last() == Some(&Place::Cut);
        if cut {
            out.cut += node.count;
        }
        // From the start of the thread on.
        steps.clear();
        for place in places.iter().rev() {
            if let Place::Code(address) = *place {
                steps.extend_from_slice(finder.steps(address));
            }
        }
        for (at, step) in steps.iter().enumerate() {
            if (step.inlined && !step.users) || last_seen.insert(step.name, index) == Some(index) {
                continue;
            }
            let (time, callers) = functions.entry(step.name).or_default();
            time.total += node.count;
            time.users |= step.users;
            if let Some(caller) = caller(steps.get(..at).unwrap_or_default(), cut) {
                *callers.entry(caller).or_default() += node.count;
            }
        }
        match node.place {
            Place::Code(address) => {
                if let Some(step) = finder.steps(address).first() {
                    functions.entry(step.name).or_default().0.own += node.count;
                }
            }
            Place::Inside(module, _) => {
                let name = paths.modules.get(module).cloned().unwrap_or_default();
                let entry = places.iter().rev().find_map(|place| match *place {
                    Place::Inside(module, offset) => Some((module, offset)),
                    _ => None,
                });
                if let Some(function) = entry.and_then(|entry| paths.functions.get(&entry)) {
                    *out.entered.entry(name.clone()).or_default().entry(function.clone()).or_default() += node.count;
                }
                let time = out.modules.entry(name).or_default();
                time.own += node.count;
                time.total += node.count;
                if let Some((name, through)) = caller(&steps, cut) {
                    let text = |index: Option<usize>| index.map(|index| finder.names.text(index));
                    let caller = Caller { name: text(name), through: text(through) };
                    *time.callers.entry(caller).or_default() += node.count;
                }
            }
            Place::Module(_) | Place::Cut => {}
        }
    }
    let text = |index: Option<usize>| index.map(|index| finder.names.text(index));
    out.functions = functions
        .into_iter()
        .map(|(name, (mut time, callers))| {
            time.callers = callers
                .into_iter()
                .map(|((name, through), count)| (Caller { name: text(name), through: text(through) }, count))
                .collect();
            (finder.names.text(name), time)
        })
        .collect();
    out
}

/// The caller and what it went through, by the names of the steps before. `None`: nothing called it.
fn caller(before: &[Step], cut: bool) -> Option<CallerIndex> {
    let nearest = before.iter().rev().find(|step| step.users || !step.inlined);
    match (nearest, before.iter().rev().find(|step| step.users)) {
        (Some(nearest), Some(user)) => Some((Some(user.name), (nearest.name != user.name).then_some(nearest.name))),
        (Some(nearest), None) if !cut => Some((Some(nearest.name), None)),
        (Some(nearest), None) => Some((None, Some(nearest.name))),
        (None, _) => cut.then_some((None, None)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Frame, Ranges};
    use crate::run::profile::tests::image;
    use crate::run::unwind::At;

    const MODULES: [&str; 2] = ["app.exe", "ntdll.dll"];

    /// The places, whether the path is whole, and how many times.
    type Stopped<'a> = (&'a [(usize, u64)], bool, usize);

    /// `places` are of the innermost function first: module 0 is the program, whose image is at 0x1000.
    fn paths(list: &[Stopped]) -> Paths {
        let mut paths = Paths::default();
        let modules = MODULES.map(str::to_owned);
        for &(places, whole, times) in list {
            let places = places.iter().map(|&(module, offset)| At { module, offset }).collect();
            let path = Path { places, whole, beyond: None };
            for _ in 0..times {
                paths.add(&path, Some(0), 0x1000, &modules);
            }
        }
        paths
    }

    fn from(name: Option<&str>, through: Option<&str>) -> Caller {
        Caller { name: name.map(str::to_owned), through: through.map(str::to_owned) }
    }

    const KERNEL: (usize, u64) = (0, 2);
    const OTHER: (usize, u64) = (0, 0x10);
    const SYSTEM: (usize, u64) = (1, 5);

    #[test]
    fn a_recursive_function_counts_once() {
        let paths = paths(&[(&[KERNEL, OTHER, KERNEL, OTHER, SYSTEM], true, 3), (&[OTHER, SYSTEM, (1, 9)], true, 1)]);
        let times = times(&image(), &Lines::default(), &paths);
        let (kernel, other) = (&times.functions["kernel"], &times.functions["other"]);
        assert_eq!((times.samples, times.cut), (4, 0));
        assert_eq!((kernel.own, kernel.total, other.own, other.total), (3, 3, 1, 4));
        assert_eq!(kernel.callers, [(from(Some("other"), None), 3)].into());
        assert!(other.callers.is_empty());
        assert!(times.modules.is_empty());
    }

    #[test]
    fn a_cut_path_says_that_the_caller_is_not_known() {
        let paths = paths(&[(&[KERNEL], false, 2), (&[SYSTEM, KERNEL], false, 1), (&[], false, 1)]);
        let times = times(&image(), &Lines::default(), &paths);
        assert_eq!((times.samples, times.cut), (4, 4));
        assert_eq!(times.functions["kernel"].callers, [(from(None, None), 3)].into());
        assert_eq!(times.modules["ntdll.dll"].callers, [(from(Some("kernel"), None), 1)].into());
    }

    #[test]
    fn inlined_callers_of_the_user_and_libraries_between() {
        // At 0x1010, `insert` of a library is inlined into `open`, and that into `other`.
        let frame = |file, function| Frame { file: Some(file), line: 1, function: Some(function) };
        let lines = Lines {
            ranges: Ranges::of([(0x1010, 0x1011, vec![frame(1, 1), frame(0, 0), frame(0, 2)])]),
            files: vec!["src/main.rs".to_owned(), "/rustc/1/library/core/src/map.rs".to_owned()],
            functions: vec!["open".to_owned(), "insert".to_owned(), "other".to_owned()],
        };
        let times = times(&image(), &lines, &paths(&[(&[KERNEL, OTHER], true, 5)]));
        assert_eq!(times.functions["kernel"].callers, [(from(Some("open"), None), 5)].into());
        assert_eq!((times.functions["open"].own, times.functions["open"].total), (0, 5));
        assert!(!times.functions.contains_key("insert"));

        // A library function that is not inlined is what the call goes through.
        let library = Lines { ranges: Ranges::of([(0x1010, 0x1011, vec![frame(1, 1)])]), ..lines };
        let mut image = image();
        image.functions[1].name = Some("insert".to_owned());
        image.functions.push(crate::model::Function { address: 0x100e, size: 1, name: Some("start".to_owned()) });
        image.functions.sort_by_key(|f| f.address);
        let times = super::times(&image, &library, &paths(&[(&[KERNEL, OTHER, (0, 0xe)], true, 1)]));
        assert_eq!(times.functions["kernel"].callers, [(from(Some("start"), Some("insert")), 1)].into());
        assert!(!times.functions["insert"].users);
    }

    #[test]
    fn stacks_have_the_names_of_the_paths() {
        // `kernel` is called by the system, which `other` called.
        let paths = paths(&[(&[SYSTEM, KERNEL, SYSTEM, OTHER], true, 3), (&[KERNEL], false, 1)]);
        let stacks = stacks(&image(), &Lines::default(), &paths);
        assert_eq!(
            stacks.callers("ntdll.dll", 4_000).unwrap(),
            "75.0 %  3 ms  ntdll.dll\n  100 %  kernel\n         other\n"
        );
        assert_eq!(
            stacks.callers("kernel", 4_000).unwrap(),
            "100.0 %  4 ms  kernel\n   75 %  other\n   25 %  an unknown function\n"
        );
    }

    /// A module with `Alloc` at 0 and a function without a name at 0x10.
    fn module() -> Image {
        let mut module = image();
        module.base = 0x1000;
        module.functions[0].name = Some("Alloc".to_owned());
        module.functions[1].name = None;
        module
    }

    #[test]
    fn functions_that_a_module_is_entered_by() {
        // `kernel` calls `Alloc`, which calls a function without a name.
        let mut one = paths(&[(&[(1, 0x10), (1, 3), KERNEL], true, 3), (&[(1, 4), OTHER], true, 1)]);
        assert_eq!(one.stopped_in(), ["ntdll.dll".to_owned()].into());
        one.name_functions("other.dll", &module());
        assert!(times(&image(), &Lines::default(), &one).entered.is_empty());
        one.name_functions("ntdll.dll", &module());
        // The names go along into another list of modules.
        let mut both = Paths::default();
        both.module("first.dll");
        both.merge(&one);
        let found = times(&image(), &Lines::default(), &both);
        assert_eq!(found.entered, [("ntdll.dll".to_owned(), [("Alloc".to_owned(), 4)].into())].into());
        assert_eq!((found.modules["ntdll.dll"].own, found.functions["kernel"].total), (4, 3));

        let stacks = stacks(&image(), &Lines::default(), &both);
        assert_eq!(
            stacks.callers("Alloc", 4_000).unwrap(),
            "100.0 %  4 ms  Alloc\n   75 %  kernel, through ntdll.dll\n   25 %  other, through ntdll.dll\n"
        );
        assert_eq!(stacks.callers("0x1010", 4_000).unwrap(), "75.0 %  3 ms  0x1010\n  100 %  kernel, through Alloc\n");
        assert_eq!(
            stacks.callers("ntdll.dll", 4_000).unwrap(),
            "100.0 %  4 ms  ntdll.dll\n   75 %  kernel\n   25 %  other\n"
        );
    }

    #[test]
    fn runs_are_joined() {
        let one = paths(&[(&[KERNEL, OTHER], true, 2), (&[SYSTEM, KERNEL], true, 1)]);
        let mut both = paths(&[(&[SYSTEM, OTHER], true, 1)]);
        both.merge(&one);
        both.merge(&one);
        let times = times(&image(), &Lines::default(), &both);
        assert_eq!((times.samples, times.functions["kernel"].total, times.modules["ntdll.dll"].own), (7, 6, 3));
    }
}
