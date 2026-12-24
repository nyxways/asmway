//! Compares the machine code of two builds. Pure: bytes in, findings out.

pub mod cfg;
pub mod diff;
pub mod find;
pub mod load;
pub mod loops;
pub mod model;
pub mod names;
pub mod pair;
pub mod report;
pub mod shape;
pub mod stack;
pub mod x86;
