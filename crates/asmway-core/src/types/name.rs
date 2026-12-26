//! The name of a type.

use std::fmt;
use std::ops::Deref;
use std::sync::OnceLock;

use crate::names;

/// Reads as the name for people, which is only made when it is asked for: a build has more than 100,000 types, and most
/// commands show a few.
#[derive(Clone, Default)]
pub struct Name {
    raw: Box<str>,
    /// `None`: the same as `raw`.
    shown: OnceLock<Option<Box<str>>>,
}

impl Name {
    /// One that is for people already.
    pub(crate) fn plain(name: String) -> Self {
        Self { raw: name.into(), shown: OnceLock::from(None) }
    }

    /// As the debug information has it.
    pub(crate) fn raw(&self) -> &str {
        &self.raw
    }

    /// Without making the name for people.
    pub(crate) fn is_empty(&self) -> bool {
        self.raw.is_empty()
    }
}

impl From<&str> for Name {
    fn from(raw: &str) -> Self {
        Self { raw: raw.into(), shown: OnceLock::new() }
    }
}

impl From<String> for Name {
    fn from(raw: String) -> Self {
        Self { raw: raw.into(), shown: OnceLock::new() }
    }
}

impl Deref for Name {
    type Target = str;

    fn deref(&self) -> &str {
        let shown = self.shown.get_or_init(|| {
            let shown = names::display(&self.raw);
            (*shown != *self.raw).then(|| shown.into())
        });
        shown.as_deref().unwrap_or(&self.raw)
    }
}

impl PartialEq for Name {
    fn eq(&self, other: &Self) -> bool {
        self.raw == other.raw
    }
}

impl Eq for Name {}

impl fmt::Display for Name {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self)
    }
}

impl fmt::Debug for Name {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&**self, f)
    }
}

#[cfg(test)]
mod tests {
    use super::Name;

    #[test]
    fn for_people_when_it_is_asked_for() {
        let name = Name::from("ref$<str$>");
        assert_eq!((name.raw(), &*name, name.to_string().as_str()), ("ref$<str$>", "&str", "&str"));
        assert_eq!(&*Name::from("app::Item"), "app::Item");
        // It is not turned a second time.
        assert_eq!(&*Name::plain("ref$<str$>".to_owned()), "ref$<str$>");
        assert!(Name::default().is_empty());
    }
}
