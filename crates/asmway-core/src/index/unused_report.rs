//! What is made and not used, as text and as JSON.

use serde::Serialize;

use super::report::{SourceRow, json, more, plural, shown_line, source_row, table};
use super::unused::{Item, Unused};
use crate::run::shares::Profile;

/// What the user's code has, at most `limit` lines of each kind. Without a limit all, also what libraries have.
#[must_use]
pub fn unused(found: &Unused, profile: Option<&Profile>, limit: Option<usize>) -> String {
    let mut text = profile.map(Profile::head).unwrap_or_default();
    let parts = [
        ("variables that are only written", &found.variables, "write"),
        ("fields that are only written", &found.fields, "write"),
        ("results that no caller uses", &found.results, "call"),
    ];
    let start = text.len();
    for (title, items, word) in parts.into_iter().filter(|(_, items, _)| !items.is_empty()) {
        let row = |item: &Item| {
            let size = item.size.map(|size| plural(usize::try_from(size).unwrap_or(usize::MAX), "byte"));
            let share = item.samples.zip(profile).map(|(samples, profile)| profile.percent_of(samples));
            let mut cells: Vec<String> = share.into_iter().collect();
            cells.extend([
                item.name.clone(),
                size.unwrap_or_default(),
                plural(item.count, word),
                shown_line(item.source.clone()),
            ]);
            cells
        };
        let rows: Vec<Vec<String>> = items
            .iter()
            .filter(|item| item.users || limit.is_none())
            .take(limit.unwrap_or(usize::MAX))
            .map(row)
            .collect();
        text.push_str(&format!("{title}: {}\n{}", items.len(), table(&rows)));
        more(&mut text, items.len() - rows.len());
    }
    if text.len() == start {
        text.push_str("nothing found\n");
    }
    if found.runtime {
        text.push_str("uses by reflection or serialization are not seen\n");
    }
    if !found.typed {
        text.push_str("no fields without debug information\n");
    }
    text
}

#[must_use]
pub fn unused_json<'a>(found: &'a Unused, profile: Option<&Profile>) -> String {
    #[derive(Serialize)]
    struct Row<'a> {
        name: &'a str,
        address: Option<String>,
        size: Option<u64>,
        /// Instructions that write it or call it.
        count: usize,
        source: Option<SourceRow>,
        /// Not in code of a library.
        own: bool,
        /// Of the time of the profile.
        share: Option<f64>,
    }
    #[derive(Serialize)]
    struct Rows<'a> {
        written_variables: Vec<Row<'a>>,
        /// `null` without debug information.
        written_fields: Option<Vec<Row<'a>>>,
        unused_results: Vec<Row<'a>>,
    }
    let row = |item: &'a Item| Row {
        name: &item.name,
        address: item.address.map(|address| format!("0x{address:x}")),
        size: item.size,
        count: item.count,
        source: source_row(item.source.clone()),
        own: item.users,
        share: item.samples.zip(profile).map(|(samples, profile)| profile.fraction(samples)),
    };
    json(Rows {
        written_variables: found.variables.iter().map(row).collect(),
        written_fields: found.typed.then(|| found.fields.iter().map(row).collect()),
        unused_results: found.results.iter().map(row).collect(),
    })
}
