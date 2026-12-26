//! The parameters and the variables of functions.

use super::{Span, TypeId};

/// WHY: columns with one text and one list of places for all. A large build has hundreds of thousands of variables, and
/// a name and a list for each were most of the allocations of reading them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Locals {
    /// The address of the function of each. Sorted after `sort`.
    functions: Vec<u64>,
    rows: Vec<Row>,
    names: String,
    spans: Vec<Span>,
}

/// The first and the end of its part of `names` and of `spans`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Row {
    name: (usize, usize),
    spans: (usize, usize),
    of: Option<TypeId>,
    parameter: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Local<'a> {
    pub name: &'a str,
    pub of: Option<TypeId>,
    pub parameter: bool,
    /// Empty: the compiler kept it nowhere, or does not say where.
    pub spans: &'a [Span],
}

impl Locals {
    /// Those of the function at the address, in the order of the debug information.
    pub fn at(&self, function: u64) -> impl Iterator<Item = Local<'_>> {
        let first = self.functions.partition_point(|&one| one < function);
        let end = self.functions.partition_point(|&one| one <= function);
        self.rows.get(first..end).unwrap_or_default().iter().filter_map(|row| self.local(row))
    }

    /// Each with the address of its function.
    pub fn iter(&self) -> impl Iterator<Item = (u64, Local<'_>)> {
        self.functions.iter().zip(&self.rows).filter_map(|(&function, row)| Some((function, self.local(row)?)))
    }

    fn local(&self, row: &Row) -> Option<Local<'_>> {
        let name = self.names.get(row.name.0..row.name.1)?;
        let spans = self.spans.get(row.spans.0..row.spans.1)?;
        Some(Local { name, of: row.of, parameter: row.parameter, spans })
    }

    pub(crate) fn push(&mut self, function: u64, one: Local<'_>) {
        let (name, span) = (self.names.len(), self.spans.len());
        self.names.push_str(one.name);
        self.spans.extend_from_slice(one.spans);
        self.functions.push(function);
        let (name, spans) = ((name, self.names.len()), (span, self.spans.len()));
        self.rows.push(Row { name, spans, of: one.of, parameter: one.parameter });
    }

    /// One more place of the last one.
    pub(crate) fn push_span(&mut self, span: Span) {
        if let Some(row) = self.rows.last_mut() {
            self.spans.push(span);
            row.spans.1 = self.spans.len();
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.rows.len()
    }

    pub(crate) fn last(&self) -> Option<Local<'_>> {
        self.local(self.rows.last()?)
    }

    /// Takes back those that came last.
    pub(crate) fn truncate(&mut self, len: usize) {
        if let Some(&Row { name, spans, .. }) = self.rows.get(len) {
            self.functions.truncate(len);
            self.rows.truncate(len);
            self.names.truncate(name.0);
            self.spans.truncate(spans.0);
        }
    }

    /// By function, for the questions after it. Only `push`, `push_span` and `truncate` may come before.
    pub(crate) fn sort(&mut self) {
        if self.functions.is_sorted() {
            return;
        }
        let mut both: Vec<(u64, Row)> = self.functions.iter().copied().zip(self.rows.iter().copied()).collect();
        both.sort_by_key(|&(function, _)| function);
        (self.functions, self.rows) = both.into_iter().unzip();
    }

    /// Adds those of the next object of an archive, whose types got other numbers.
    pub(crate) fn add(&mut self, more: &Self, first_type: usize) {
        for (function, one) in more.iter() {
            self.push(function, Local { of: one.of.map(|of| of + first_type), ..one });
        }
        self.sort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::At;

    fn span(from: u64) -> Span {
        Span { from, to: from + 1, at: At::Fixed(from), part: None }
    }

    #[test]
    fn by_function_in_the_order_that_they_came() {
        let one = |name| Local { name, of: Some(1), parameter: false, spans: &[] };
        let mut all = Locals::default();
        all.push(9, one("a"));
        all.push_span(span(1));
        all.push_span(span(2));
        all.push(5, Local { spans: &[span(3)], ..one("bc") });
        all.push(9, one(""));
        let kept = all.clone();
        all.push(7, Local { spans: &[span(4)], ..one("gone") });
        all.truncate(3);
        assert_eq!(all, kept);
        all.truncate(3);
        assert_eq!((all.len(), all.last()), (3, Some(one(""))));

        all.sort();
        let of = |function| all.at(function).collect::<Vec<_>>();
        assert_eq!(of(9), [Local { spans: &[span(1), span(2)], ..one("a") }, one("")]);
        assert_eq!(of(5), [Local { spans: &[span(3)], ..one("bc") }]);
        assert_eq!(of(7), []);

        let mut more = Locals::default();
        more.push(7, one("d"));
        all.add(&more, 10);
        assert_eq!(all.at(7).collect::<Vec<_>>(), [Local { of: Some(11), ..one("d") }]);
        assert_eq!(all.iter().map(|(function, _)| function).collect::<Vec<_>>(), [5, 7, 9, 9]);
    }
}
