//! What is known of AArch64.
//!
//! Registers in the numbers of the model: sp is 4 and x29, the frame pointer, is 5. x0 to x3 and x6 to x28 keep their
//! numbers, x30 is 30, and x4 and x5 are 31 and 29. xzr is no register. v0 to v31 are the vector registers.

mod condition;
mod decode;
mod facts;
mod text;

pub use condition::{condition, reads_flags, sets_flags};
pub use decode::decode;
pub(crate) use facts::register_number;
pub(crate) use text::address_of;
pub use text::{register, text};
