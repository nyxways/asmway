//! What a text names.

use std::collections::BTreeSet;

use super::{Index, Symbol};

/// The most names that a message lists.
const LISTED: usize = 10;

/// What was asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sought {
    /// Into `Index::symbols`. All have one name. Empty: `place` has no name.
    pub symbols: Vec<usize>,
    /// Only this place in them.
    pub place: Option<Place>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    /// From the start of the symbol.
    Offset(u64),
    /// In the only file.
    Address(u64),
}

impl Index<'_> {
    /// An address such as `0x140012a0`, or a name as `named` takes it, with or without an offset in it: `parse+0x18`, or
    /// `parse@18` as `show --full` writes it.
    ///
    /// # Errors
    /// Why it names nothing, or not one thing.
    pub fn seek(&self, text: &str) -> Result<Sought, String> {
        if let Some(address) = text.strip_prefix("0x").and_then(|digits| u64::from_str_radix(digits, 16).ok()) {
            if self.files.len() != 1 {
                return Err(format!("{text} can be in any of the files; give one file"));
            }
            return match self.at(0, address) {
                Some((symbol, 0)) => Ok(Sought { symbols: vec![symbol], place: None }),
                Some((symbol, offset)) => Ok(Sought { symbols: vec![symbol], place: Some(Place::Offset(offset)) }),
                None if self.files.iter().any(|file| file.image.read(address, 1).is_some()) => {
                    Ok(Sought { symbols: Vec::new(), place: Some(Place::Address(address)) })
                }
                None => Err(format!("{text} is not in the file")),
            };
        }
        // The given name of a place inside a variable or a function.
        for (file, source) in self.files.iter().enumerate() {
            let named = source.image.given.places.iter().find(|(_, label)| label.name.as_deref() == Some(text));
            if let Some((symbol, offset)) = named.and_then(|(&address, _)| self.at(file, address)).filter(|at| at.1 > 0)
            {
                return Ok(Sought { symbols: vec![symbol], place: Some(Place::Offset(offset)) });
            }
        }
        let offset =
            [text.rsplit_once("+0x"), text.rsplit_once('@')].into_iter().flatten().find_map(|(name, digits)| {
                let digits = digits.strip_prefix("0x").unwrap_or(digits);
                Some((name, u64::from_str_radix(digits, 16).ok()?))
            });
        match (self.named(text), offset) {
            (Ok(symbols), _) => Ok(Sought { symbols, place: None }),
            (Err(_), Some((name, offset))) => {
                Ok(Sought { symbols: self.named(name)?, place: Some(Place::Offset(offset)) })
            }
            (Err(message), None) => Err(message),
        }
    }

    /// The symbols of the one name that is `text`, or else that ends in `::text`, or else that has it in it.
    fn named(&self, text: &str) -> Result<Vec<usize>, String> {
        let end = format!("::{text}");
        let any = |symbol: &Symbol, fits: &dyn Fn(&str) -> bool| {
            fits(&symbol.name) || symbol.plain.as_deref().is_some_and(fits)
        };
        let whole = |symbol: &Symbol| any(symbol, &|name| name == text) || symbol.raw.as_deref() == Some(text);
        let last = |symbol: &Symbol| any(symbol, &|name| name.ends_with(&end));
        let part = |symbol: &Symbol| any(symbol, &|name| name.contains(text));
        let stages: [&dyn Fn(&Symbol) -> bool; 3] = [&whole, &last, &part];
        for fits in stages {
            let found: Vec<usize> = (0..).zip(&self.symbols).filter(|(_, s)| fits(s)).map(|(at, _)| at).collect();
            let names: BTreeSet<&str> =
                found.iter().filter_map(|&at| self.symbols.get(at)).map(|symbol| symbol.name.as_str()).collect();
            match names.len() {
                0 => {}
                1 => return Ok(found),
                count => {
                    let list: Vec<&str> = names.into_iter().take(LISTED).collect();
                    return Err(format!(
                        "{count} names have {text} in them, give the whole name of one\n  {}",
                        list.join("\n  ")
                    ));
                }
            }
        }
        Err(format!("nothing has {text} in its name"))
    }

    /// The symbols whose name has the text in it, or fits it where it has a `*`. Upper and lower case are the same. By name.
    #[must_use]
    pub fn find(&self, text: &str) -> Vec<usize> {
        let text = text.to_lowercase();
        let fits = |name: &str| {
            let name = name.to_lowercase();
            if text.contains('*') { is_like(&name, &text) } else { name.contains(&text) }
        };
        let mut found: Vec<(bool, &str, usize)> = (0..)
            .zip(&self.symbols)
            .filter(|(_, symbol)| {
                [Some(&symbol.name), symbol.plain.as_ref(), symbol.raw.as_ref()]
                    .into_iter()
                    .flatten()
                    .any(|name| fits(name))
            })
            // Those that are only an address come last.
            .map(|(at, symbol)| (symbol.name.starts_with("0x"), symbol.name.as_str(), at))
            .collect();
        found.sort_unstable();
        found.into_iter().map(|(.., at)| at).collect()
    }
}

/// Whether the name is the pattern, in which a `*` stands for any text.
#[must_use]
pub fn is_like(name: &str, pattern: &str) -> bool {
    let parts: Vec<&str> = pattern.split('*').collect();
    let [first, middle @ .., last] = parts.as_slice() else { return name == pattern };
    let Some(mut rest) = name.strip_prefix(first) else { return false };
    for part in middle {
        let Some((_, after)) = rest.split_once(*part) else { return false };
        rest = after;
    }
    rest.ends_with(last)
}

#[cfg(test)]
mod tests {
    use super::is_like;
    use crate::index::{Index, Source};
    use crate::model::{Function, Image, Lines};

    #[test]
    fn functions_without_a_name_come_last() {
        let function = |address, name: Option<&str>| Function { address, size: 1, name: name.map(str::to_owned) };
        let image = Image { functions: vec![function(0x10, None), function(0x20, Some("b"))], ..Image::default() };
        let lines = Lines::default();
        let index = Index::new(vec![Source { name: "app.exe", image: &image, lines: &lines }]);
        let names: Vec<&str> = index.find("*").into_iter().map(|at| index.symbols[at].name.as_str()).collect();
        assert_eq!(names, ["b", "0x10"]);
    }

    #[test]
    fn stars() {
        assert!(is_like("a::parse_header", "*parse*"));
        assert!(is_like("a::parse", "a::*"));
        assert!(is_like("a::parse", "a::*se"));
        assert!(is_like("abab", "*ab"));
        assert!(!is_like("a::parse", "parse*"));
        // The parts do not share a letter.
        assert!(!is_like("aba", "ab*ba"));
        assert!(is_like("anything", "**"));
        assert!(is_like("a", "a") && !is_like("ab", "a"));
    }
}
