//! Copies of code that is in no module: what a JIT made, while the program that made it is still there.

use std::collections::BTreeMap;

use crate::Seen;
use crate::policy::PAGE;

/// Code is copied in parts of this size.
const PART: u64 = 1 << 16;
/// Words of a stack that are looked at for return addresses, from the innermost.
const SCANNED: usize = 1 << 13;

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
            self.copy(base, &read, seen);
        }
    }

    /// Copies again the parts that a return address on `stack` points into where the copy has zeros: code that was
    /// made after the copy and that no thread was stopped in, only in what it calls.
    pub(crate) fn refresh(&mut self, stack: &[u8], read: impl Fn(u64, &mut [u8]), seen: &mut dyn FnMut(Seen<'_>)) {
        let ends = (self.0.first_key_value(), self.0.last_key_value());
        let (Some((&low, _)), Some((&high, _))) = ends else { return };
        for &word in stack.as_chunks::<8>().0.iter().take(SCANNED) {
            // The last bytes of the call that would return there.
            let Some(address) = u64::from_le_bytes(word).checked_sub(2) else { continue };
            if address < low || address >= high.saturating_add(PART) {
                continue;
            }
            let Some((&base, bytes)) = self.0.range(..=address).next_back() else { continue };
            let at = usize::try_from(address - base).unwrap_or(usize::MAX);
            if bytes.get(at..at.saturating_add(2)) != Some(&[0, 0]) {
                continue;
            }
            let mut now = [0; 2];
            read(address, &mut now);
            if now != [0, 0] {
                self.copy(base, &read, seen);
            }
        }
    }

    fn copy(&mut self, base: u64, read: &impl Fn(u64, &mut [u8]), seen: &mut dyn FnMut(Seen<'_>)) {
        let mut bytes = vec![0; PART as usize];
        for (page, into) in (0..).zip(bytes.chunks_mut(PAGE as usize)) {
            read(base + page * PAGE, into);
        }
        seen(Seen::Code { base, bytes: &bytes });
        self.0.insert(base, bytes);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_made_after_the_copy_is_copied_again_when_a_call_returns_to_it() {
        const AT: u64 = 16 * PART;
        let made = std::cell::Cell::new(false);
        let read = |address: u64, into: &mut [u8]| {
            // Code at 0x100 that comes later.
            for (address, byte) in (address..).zip(into) {
                *byte = u8::from(made.get() || address != AT + 0x100 && address != AT + 0x101);
            }
        };
        let mut copies = Copies::default();
        let mut copied = Vec::new();
        let mut seen = |part: Seen<'_>| {
            if let Seen::Code { base, .. } = part {
                copied.push(base);
            }
        };
        copies.take(AT + 8, read, &mut seen);
        let stack = (AT + 0x102).to_le_bytes();
        // Nothing to copy while it is not there, and once when it is.
        copies.refresh(&stack, read, &mut seen);
        made.set(true);
        copies.refresh(&stack, read, &mut seen);
        copies.refresh(&stack, read, &mut seen);
        assert_eq!(copied, [AT - PART, AT, AT]);
    }
}
