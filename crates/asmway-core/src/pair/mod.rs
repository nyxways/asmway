//! Which parts of two builds belong together.

mod functions;
mod loops;

pub use functions::functions;
pub(crate) use functions::same_code;
pub use loops::loops;
