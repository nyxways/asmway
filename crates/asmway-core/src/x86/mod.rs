//! What is known of x86-64. No other module knows an instruction set.

mod decode;
mod facts;
mod text;

pub use decode::decode;
pub use text::text;
