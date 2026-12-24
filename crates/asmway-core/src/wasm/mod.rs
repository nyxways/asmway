//! What is known of WebAssembly.
//!
//! An operator is an instruction and its address is its offset in the file. Locals and the places of the operand stack
//! are the registers of the model: local n is n for n below 4 and n + 2 for the next ones, up to 47; the place at depth d
//! of the stack is 63 - d, down to 48. What does not fit is no register. 4 and 5 are not used.

mod condition;
mod decode;
mod expression;
mod text;

pub use condition::{condition, sets_flags};
pub use decode::decode;
pub use expression::statements;
pub use text::{register, text};
