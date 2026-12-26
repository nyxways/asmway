//! The times of repeated runs, written to a file and compared with those of another build.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::run::calls::{Caller, Time, Times};
use crate::run::cycles::{FEWEST_RUNS, grouped, median, range};
use crate::run::profile::Samples;
use crate::run::stacks::{Builder, Stacks};

/// Raised when a program that reads the file would have to change.
const FORMAT: u32 = 1;
/// The chance that a change that is shown is noise, for one function. There are many.
const OUTSIDE: f64 = 0.01;
/// A change is shown from this share of the time of the whole program on.
const LEAST: f64 = 0.01;
/// And from this share of the time of the function on: the clock of the processor differs that much from one series of
/// runs to the next.
const DRIFT: f64 = 0.03;
/// The most functions in one list.
const LIMIT: usize = 20;

/// All times are in microseconds of processor time, one for each run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Saved {
    format: u32,
    /// The id of the build that was profiled. Missing in a file from before samples were kept by offset.
    #[serde(default)]
    build: Option<String>,
    runs: Vec<Run>,
    /// By name.
    functions: BTreeMap<String, Row>,
    /// Other modules, by file name.
    modules: BTreeMap<String, Row>,
    /// Who called whom, over all runs. A file of an earlier version has none.
    #[serde(default)]
    stacks: Stacks,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Run {
    time: u64,
    samples: u64,
    /// Samples whose calls are known in part only.
    cut: u64,
    /// Samples in the program, by offset from where it is loaded.
    #[serde(default)]
    at: BTreeMap<u64, u64>,
    /// Samples in other modules, by the file name of the module.
    #[serde(default)]
    elsewhere: BTreeMap<String, u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Row {
    #[serde(rename = "self")]
    own: Vec<u64>,
    total: Vec<u64>,
    /// The code of a library, such as the standard one.
    library: bool,
    callers: Vec<CallerRow>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct CallerRow {
    /// `null`: not known.
    name: Option<String>,
    through: Option<String>,
    /// The part of `total` that it called, over all runs.
    time: u64,
}

impl Saved {
    /// One item for each run. The samples are kept by offset from `base`, where the program is loaded.
    #[must_use]
    pub fn new(build: &str, base: u64, runs: &[(Times, Stacks, Duration, Samples)]) -> Self {
        let mut out = Self {
            format: FORMAT,
            build: Some(build.to_owned()),
            runs: Vec::new(),
            functions: BTreeMap::new(),
            modules: BTreeMap::new(),
            stacks: Stacks::default(),
        };
        let mut all = Builder::default();
        let mut callers = [BTreeMap::new(), BTreeMap::new()];
        for (at, (times, stacks, time, hits)) in runs.iter().enumerate() {
            let time = u64::try_from(time.as_micros()).unwrap_or(u64::MAX);
            let of = |count: u64| {
                let part = u128::from(count) * u128::from(time) / u128::from(times.samples.max(1));
                u64::try_from(part).unwrap_or(u64::MAX)
            };
            all.add(stacks, of);
            let offsets = hits.at.iter().map(|(&address, &count)| (address.wrapping_sub(base), count));
            let elsewhere = hits.elsewhere.clone();
            out.runs.push(Run { time, samples: times.samples, cut: times.cut, at: offsets.collect(), elsewhere });
            let lists = [(&times.functions, &mut out.functions), (&times.modules, &mut out.modules)];
            for ((from, into), callers) in lists.into_iter().zip(&mut callers) {
                for (name, time) in from {
                    let row = into.entry(name.clone()).or_insert_with(|| Row {
                        own: vec![0; runs.len()],
                        total: vec![0; runs.len()],
                        library: true,
                        callers: Vec::new(),
                    });
                    row.library &= !time.users;
                    fill(row, at, time, of);
                    let known: &mut BTreeMap<Caller, u64> = callers.entry(name.clone()).or_default();
                    for (caller, &count) in &time.callers {
                        *known.entry(caller.clone()).or_default() += of(count);
                    }
                }
            }
        }
        for (rows, callers) in [&mut out.functions, &mut out.modules].into_iter().zip(callers) {
            for (name, callers) in callers {
                let Some(row) = rows.get_mut(&name) else { continue };
                row.callers = callers
                    .into_iter()
                    .map(|(caller, time)| CallerRow { name: caller.name, through: caller.through, time })
                    .collect();
                row.callers.sort_by_key(|caller| std::cmp::Reverse(caller.time));
            }
        }
        out.stacks = all.finish();
        out
    }

    /// The id of the build that was profiled. `None` in a file from before samples were kept by offset.
    #[must_use]
    pub fn build(&self) -> Option<&str> {
        self.build.as_deref()
    }

    /// The samples of all runs, by offset from where the program is loaded. `None` as for `build`.
    #[must_use]
    pub fn samples(&self) -> Option<Samples> {
        self.build.as_ref()?;
        let mut all = Samples::default();
        for run in &self.runs {
            for (&offset, &count) in &run.at {
                *all.at.entry(offset).or_default() += count;
            }
            for (module, &count) in &run.elsewhere {
                *all.elsewhere.entry(module.clone()).or_default() += count;
            }
        }
        Some(all)
    }

    /// The processor time of all runs.
    #[must_use]
    pub fn time(&self) -> Duration {
        Duration::from_micros(self.times().into_iter().fold(0, u64::saturating_add))
    }

    /// `None` when it is no saved profile, or one of another version.
    #[must_use]
    pub fn read(text: &str) -> Option<Self> {
        serde_json::from_str(text).ok().filter(|saved: &Self| saved.format == FORMAT && saved.is_whole())
    }

    fn is_whole(&self) -> bool {
        let runs = self.runs.len();
        self.stacks.is_whole()
            && self
                .functions
                .values()
                .chain(self.modules.values())
                .all(|row| row.own.len() == runs && row.total.len() == runs)
    }

    /// `None`: a file of an earlier version.
    #[must_use]
    pub fn stacks(&self) -> Option<&Stacks> {
        (self.stacks != Stacks::default()).then_some(&self.stacks)
    }

    /// The callers of a function, as `Stacks::callers` gives them, below what was measured.
    #[must_use]
    pub fn callers(&self, name: &str) -> Option<String> {
        let micros = self.times().into_iter().fold(0_u64, u64::saturating_add);
        let runs = self.runs.len();
        let s = if runs == 1 { "" } else { "s" };
        let measured = format!("measured: {runs} run{s}, {} ms of processor time\n", milliseconds(micros));
        Some(measured + &self.stacks.callers(name, micros)?)
    }

    #[must_use]
    pub fn json(&self) -> String {
        serde_json::to_string_pretty(self).map(|text| text + "\n").unwrap_or_default()
    }

    fn times(&self) -> Vec<u64> {
        self.runs.iter().map(|run| run.time).collect()
    }
}

fn fill(row: &mut Row, at: usize, time: &Time, of: impl Fn(u64) -> u64) {
    for (list, count) in [(&mut row.own, time.own), (&mut row.total, time.total)] {
        if let Some(place) = list.get_mut(at) {
            *place = of(count);
        }
    }
}

/// How the time of one function or of the program changed, in microseconds.
struct Change {
    old: u64,
    new: u64,
    low: f64,
    high: f64,
}

impl Change {
    /// `None` when it can be noise.
    fn of(old: &[u64], new: &[u64]) -> Option<Self> {
        let (low, high) = range(old, new, OUTSIDE, |old, new| new as f64 - old as f64)?;
        (low > 0.0 || high < 0.0).then_some(Self {
            old: median(&mut old.to_vec())?,
            new: median(&mut new.to_vec())?,
            low,
            high,
        })
    }

    fn by(&self) -> f64 {
        self.new as f64 - self.old as f64
    }

    fn is_drift(&self) -> bool {
        self.by().abs() < self.old as f64 * DRIFT
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verdict {
    pub text: String,
    /// The program or a function takes more time. `None`: too few runs to tell.
    pub slower: Option<bool>,
}

/// The functions whose time changed by more than the noise, the greatest change first.
#[must_use]
pub fn compare(old: &Saved, new: &Saved) -> Verdict {
    if old.runs.len() < FEWEST_RUNS || new.runs.len() < FEWEST_RUNS {
        let text = format!("too few runs to compare\nProfile each build with --runs {FEWEST_RUNS} or more.\n");
        return Verdict { text, slower: None };
    }
    let (old_times, new_times) = (old.times(), new.times());
    let old_time = median(&mut old_times.clone()).unwrap_or_default();
    let new_time = median(&mut new_times.clone()).unwrap_or_default();
    let mut text = format!("measured: {} -> {} ms of processor time", milliseconds(old_time), milliseconds(new_time));
    let whole = Change::of(&old_times, &new_times).filter(|change| !change.is_drift());
    match &whole {
        Some(change) => {
            let percent = |by: f64| by / old_time.max(1) as f64 * 100.0;
            let _ = writeln!(
                text,
                ", {:+.1} % ({:+.1} to {:+.1} %)",
                percent(change.by()),
                percent(change.low),
                percent(change.high)
            );
        }
        None => text.push_str(", no difference that can be told from noise\n"),
    }

    let least = old_time as f64 * LEAST;
    let changes = |old: &BTreeMap<String, Row>, new: &BTreeMap<String, Row>, of: fn(&Row) -> &Vec<u64>| {
        let names: BTreeSet<&String> = old.keys().chain(new.keys()).collect();
        let side = |rows: &BTreeMap<String, Row>, runs: usize, name: &String| {
            rows.get(name).map_or_else(|| vec![0; runs], |row| of(row).clone())
        };
        let mut found: Vec<(String, Change)> = names
            .into_iter()
            .filter_map(|name| {
                let change = Change::of(&side(old, old_times.len(), name), &side(new, new_times.len(), name))?;
                (change.by().abs() >= least && !change.is_drift()).then(|| (name.clone(), change))
            })
            .collect();
        found.sort_by(|(_, a), (_, b)| b.by().abs().total_cmp(&a.by().abs()));
        found
    };
    let own = changes(&old.functions, &new.functions, |row| &row.own);
    let mut total = changes(&old.functions, &new.functions, |row| &row.total);
    let modules = changes(&old.modules, &new.modules, |row| &row.own);
    let slower = whole.is_some_and(|change| change.by() > 0.0)
        || [&own, &total, &modules].iter().any(|list| list.iter().any(|(_, change)| change.by() > 0.0));
    // The same change is said once, and what a library calls is mostly the program itself.
    let library = |name: &String| [old, new].iter().any(|side| side.functions.get(name).is_some_and(|row| row.library));
    total.retain(|(name, change)| {
        !library(name) && !own.iter().any(|(other, own)| other == name && (own.by() - change.by()).abs() < least)
    });
    for (title, list) in
        [("In the functions themselves:", own), ("With what they call:", total), ("Other modules:", modules)]
    {
        if list.is_empty() {
            continue;
        }
        let _ = writeln!(text, "{title}");
        let rows: Vec<_> = list
            .iter()
            .take(LIMIT)
            .map(|(name, change)| {
                let share = |time: u64, all: u64| time as f64 / all.max(1) as f64 * 100.0;
                let shares = format!("{:.1} -> {:.1} %", share(change.old, old_time), share(change.new, new_time));
                (format!("{:+.1} ms", change.by() / 1000.0), shares, name)
            })
            .collect();
        let width = |of: fn(&(String, String, &String)) -> usize| rows.iter().map(of).max().unwrap_or_default();
        let (by, shares) = (width(|row| row.0.len()), width(|row| row.1.len()));
        for (change, share, name) in &rows {
            let _ = writeln!(text, "{change:>by$}  {share:>shares$}  {name}");
        }
    }
    Verdict { text, slower: Some(slower) }
}

fn milliseconds(time: u64) -> String {
    grouped((u128::from(time) + 500) / 1000)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One run for each item: the time of `hash`, of 1000 samples in 1000 ms, that `open` calls.
    fn saved(runs: &[u64]) -> Saved {
        let run = |&count: &u64| {
            let caller = Caller { name: Some("open".to_owned()), through: None };
            let hash = Time { own: count, total: count, callers: [(caller, count)].into(), users: true };
            let time = |own, total, users| Time { own, total, users, ..Time::default() };
            let functions = [
                ("hash".to_owned(), hash),
                ("open".to_owned(), time(0, count + 100, true)),
                ("std::start".to_owned(), time(0, count + 100, false)),
                ("main".to_owned(), time(1000 - count, 1000, true)),
            ];
            let times = Times { samples: 1000, cut: 1, functions: functions.into(), modules: BTreeMap::new() };
            (times, Stacks::default(), Duration::from_secs(1), Samples::default())
        };
        Saved::new("build", 0, &runs.iter().map(run).collect::<Vec<_>>())
    }

    #[test]
    fn a_file_reads_back() {
        let saved = saved(&[100, 110]);
        assert_eq!(Saved::read(&saved.json()), Some(saved.clone()));
        let json: serde_json::Value = serde_json::from_str(&saved.json()).unwrap();
        let expected = serde_json::json!({ "time": 1_000_000, "samples": 1000, "cut": 1, "at": {}, "elsewhere": {} });
        assert_eq!(json["runs"][1], expected);
        assert_eq!(
            json["functions"]["hash"],
            serde_json::json!({
                "self": [100_000, 110_000],
                "total": [100_000, 110_000],
                "library": false,
                "callers": [{ "name": "open", "through": null, "time": 210_000 }],
            })
        );
        assert_eq!(json["functions"]["std::start"]["library"], true);
        for text in ["", "{}", "[]", &saved.json().replace("\"format\": 1", "\"format\": 2")] {
            assert_eq!(Saved::read(text), None);
        }
        assert_eq!(Saved::read(&saved.json().replacen("110000", "110000, 1", 1)), None);
    }

    #[test]
    fn what_got_slower_and_faster() {
        let (old, new) = (saved(&[100, 101, 99, 100, 102]), saved(&[300, 301, 299, 300, 302]));
        let verdict = compare(&old, &new);
        assert_eq!(
            verdict.text,
            "measured: 1,000 -> 1,000 ms of processor time, no difference that can be told from noise\n\
             In the functions themselves:\n+200.0 ms  10.0 -> 30.0 %  hash\n-200.0 ms  90.0 -> 70.0 %  main\n\
             With what they call:\n+200.0 ms  20.0 -> 40.0 %  open\n"
        );
        assert_eq!(verdict.slower, Some(true));
        let same = compare(&old, &old);
        assert_eq!((same.text.lines().count(), same.slower), (1, Some(false)));
    }

    #[test]
    fn a_function_of_one_side_only() {
        let old = saved(&[100; 5]);
        let mut new = old.clone();
        new.functions.remove("hash");
        let verdict = compare(&old, &new);
        assert!(verdict.text.contains("-100.0 ms  10.0 -> 0.0 %  hash\n"));
        assert_eq!(verdict.slower, Some(false));
        assert_eq!(compare(&new, &old).slower, Some(true));
    }

    #[test]
    fn the_whole_program_and_drift() {
        let old = saved(&[100; 5]);
        let timed = |time| {
            let mut new = old.clone();
            new.runs.iter_mut().for_each(|run| run.time = time);
            compare(&old, &new)
        };
        assert_eq!(timed(1_100_000).slower, Some(true));
        assert!(timed(1_100_000).text.starts_with("measured: 1,000 -> 1,100 ms of processor time, +10.0 % (+10.0 to"));
        assert_eq!(timed(900_000).slower, Some(false));
        assert_eq!(timed(1_020_000).slower, Some(false));
    }

    #[test]
    fn too_few_runs() {
        let verdict = compare(&saved(&[100; 4]), &saved(&[300; 9]));
        assert_eq!(verdict.slower, None);
        assert_eq!(verdict.text, "too few runs to compare\nProfile each build with --runs 5 or more.\n");
    }

    #[test]
    fn callers_over_all_runs() {
        let stacks = |time| {
            let mut one = Builder::default();
            let main = one.name("main", false);
            let hash = one.name("hash", false);
            let at = one.node(None, Some(main), 100 - time);
            one.node(Some(at), Some(hash), time);
            one.finish()
        };
        let run = |time| {
            (Times { samples: 100, ..Times::default() }, stacks(time), Duration::from_secs(1), Samples::default())
        };
        let saved = Saved::read(&Saved::new("build", 0, &[run(10), run(30)]).json()).unwrap();
        let text = "measured: 2 runs, 2,000 ms of processor time\n20.0 %  400 ms  hash\n  100 %  main\n";
        assert_eq!(saved.callers("hash").as_deref(), Some(text));
        assert_eq!(saved.callers("nobody"), None);
        // One that an earlier version wrote.
        let old = saved.json().replace("\"stacks\"", "\"other\"");
        assert!(Saved::read(&old).unwrap().stacks().is_none());
    }

    #[test]
    fn samples_are_kept_by_offset_and_summed() {
        let run = |at: &[(u64, u64)]| {
            let hits = Samples { at: at.iter().copied().collect(), elsewhere: [("a.dll".to_owned(), 2)].into() };
            (Times::default(), Stacks::default(), Duration::from_secs(1), hits)
        };
        let saved = Saved::read(&Saved::new("abc", 0x1000, &[run(&[(0x1010, 3)]), run(&[(0x1010, 1)])]).json());
        let saved = saved.unwrap();
        assert_eq!(saved.build(), Some("abc"));
        let samples = saved.samples().unwrap();
        assert_eq!(samples.at, [(0x10, 4)].into());
        assert_eq!(samples.elsewhere, [("a.dll".to_owned(), 4)].into());
        assert_eq!(saved.time(), Duration::from_secs(2));
    }

    #[test]
    fn a_file_before_samples_by_offset_has_none() {
        let text = saved(&[100]).json().replace("\"build\": \"build\"", "\"other\": 0");
        let old = Saved::read(&text).unwrap();
        assert_eq!((old.build(), old.samples()), (None, None));
    }
}
