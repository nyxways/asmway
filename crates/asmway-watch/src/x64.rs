//! What x86-64 code does, whatever the system.

/// Whether the instruction at `from`, after which rsp is 8 lower, was a call: the new top of the stack is the address
/// behind it, and it did not go on there.
pub(crate) fn is_call(from: u64, rip: u64, top: u64) -> bool {
    (2..=15).contains(&top.wrapping_sub(from)) && rip != top
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tells_a_call_from_a_push() {
        assert!(is_call(0x1000, 0x2000, 0x1005));
        assert!(is_call(0x1000, 0x2000, 0x1002));
        // A push goes on to the next instruction.
        assert!(!is_call(0x1000, 0x1002, 0x1002));
        assert!(!is_call(0x1000, 0x1001, 0x7fff_0000));
        assert!(!is_call(0x1000, 0x2000, 0x0fff));
    }
}
