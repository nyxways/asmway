//! Reads the machine code of builds. Pure: bytes in, findings and text out.

mod a64;
pub mod cfg;
pub mod chart;
pub mod describe;
pub mod diff;
pub mod export;
pub mod find;
pub mod isa;
pub mod load;
pub mod loops;
pub mod model;
pub mod names;
pub mod pair;
pub mod passes;
pub mod rank;
pub mod reasons;
pub mod remarks;
pub mod report;
pub mod run;
pub mod shape;
pub mod show;
pub mod stack;
pub mod structure;
pub mod turn;
pub mod values;
mod wasm;
mod x86;
