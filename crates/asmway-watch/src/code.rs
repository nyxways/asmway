//! Copies of code that is in no module: what a JIT made, while the program that made it is still there.

use std::collections::BTreeMap;

use crate::Seen;

/// Code is copied in parts of this size.
const PART: u64 = 1 << 16;
const PAGE: u64 = 4096;

/// The parts that were copied, by their address.
#[derive(Default)]
pub(crate) struct Copies(BTreeMap<u64, Vec<u8>>);

impl Copies {
    /// Copies the part at an address that is in no module, and the part before it, where its callers can be. `read`
    /// leaves what it cannot read as it is.
    pub(crate) fn take(&mut self, address: u64, read: impl Fn(u64, &mut [u8]), seen: &mut dyn FnMut(Seen<'_>)) {
        let part = address & !(PART - 1);
        for base in [part.saturating_sub(PART), part] {
            let known = self.0.get(&base);
            // Zeros at the address: the code came after the copy.
            let stale = base == part
                && known.is_some_and(|bytes| {
                    let at = usize::try_from(address - base).unwrap_or_default();
                    bytes.get(at..).and_then(<[u8]>::first_chunk::<2>).is_none_or(|bytes| *bytes == [0, 0])
                });
            if known.is_some() && !stale {
                continue;
            }
            let mut bytes = vec![0; PART as usize];
            for (page, into) in (0..).zip(bytes.chunks_mut(PAGE as usize)) {
                read(base + page * PAGE, into);
            }
            seen(Seen::Code { base, bytes: &bytes });
            self.0.insert(base, bytes);
        }
    }
}
