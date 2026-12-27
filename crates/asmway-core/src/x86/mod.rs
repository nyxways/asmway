//! What is known of x86-64.

mod condition;
mod decode;
mod facts;
mod memory;
mod text;

pub use condition::{condition, mnemonic, reads_flags, sets_flags};
pub use decode::decode;
pub(crate) use memory::{LONGEST, Masked, REGISTER_BYTES, Running, Span, VECTOR, VECTORS};
pub use text::{register, text};
