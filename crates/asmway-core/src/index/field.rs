//! Who uses a field of a type, through any pointer whose type is known.

use super::{Index, Use, UseKind};
use crate::types::{Types, Wanted};
use crate::{cfg, fields, isa, parallel};

/// The uses of a field in all functions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldUses {
    /// The type and the field.
    pub name: String,
    /// By kind, and each with what the instruction uses: `store.items.len`.
    pub uses: Vec<(Use, Option<String>)>,
    /// Instructions that use memory behind a pointer to something that is not known.
    pub unknown: usize,
}

impl Index<'_> {
    /// `types` and `wanted` are those of each file.
    #[must_use]
    pub fn field_uses(&self, name: String, types: &[Types], wanted: &[Wanted]) -> FieldUses {
        let mut all = FieldUses { name, uses: Vec::new(), unknown: 0 };
        for (file, ((source, types), wanted)) in self.files.iter().zip(types).zip(wanted).enumerate() {
            let image = source.image;
            let found = parallel::map(image.functions.len(), |at| {
                let function = image.functions.get(at)?;
                let cfg = cfg::build(function.address, isa::decode(image, function));
                Some(fields::uses(image, function, &cfg, types, wanted))
            });
            for (found, unknown) in found.into_iter().flatten() {
                all.unknown += unknown;
                all.uses.extend(found.into_iter().map(|(address, kind, name)| {
                    let from = self.at(file, address).map(|(symbol, _)| symbol);
                    (Use { kind, file, address, from, to: None, target: 0, called_at: None }, name)
                }));
            }
        }
        all.uses.sort_by_key(|(one, _): &(Use, _)| -> UseKind { one.kind });
        all
    }
}
