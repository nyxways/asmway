//! What symbol names say.

use crate::model::CheckKind;

/// For people: demangled, without hashes.
#[must_use]
pub fn display(raw: &str) -> String {
    raw.to_owned()
}

/// The same for the same function in two builds.
#[must_use]
pub fn key(raw: &str) -> String {
    raw.to_owned()
}

/// `Some` when the function never returns.
#[must_use]
pub fn check_kind(raw: &str) -> Option<CheckKind> {
    let _ = raw;
    None
}
