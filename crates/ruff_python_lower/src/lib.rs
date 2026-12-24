//! Lowers a declared slice of a Python code base to Rust.
//!
//! ```text
//! <config>.toml ─► source   parse the slice; methods of each model in override order
//!                ─► lower    function bodies → Rust over ruff_python_polyfill
//!                ─► emit     lib.rs with a method table, one function per definition
//!                ─► report   Codegraph store (rows, files, residuals) and slag report
//! ```
//!
//! It is the Python counterpart of `rails-compiler`: the application appears
//! only in the config file, and what does not lower is a typed residual whose
//! function raises when it is reached.

pub mod config;
pub mod emit;
pub mod lower;
mod names;
pub mod overrides;
pub mod report;
pub mod source;

use anyhow::Result;

use crate::config::Config;
use crate::lower::{Lowerer, Program};
use crate::source::Slice;

/// Everything one run produces, before it is written.
pub struct Compiled {
    pub slice: Slice,
    pub program: Program,
}

/// Compile the slice of `config`, reading source files with `read`.
pub fn compile(config: &Config, read: &dyn Fn(&str) -> Result<String>) -> Result<Compiled> {
    let slice = Slice::load(config, read)?;
    slice.check_boundary(&config.boundary)?;
    let program = Lowerer::new(&slice, config).run()?;
    Ok(Compiled { slice, program })
}
