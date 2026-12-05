//! Write a Codegraph store (`<crate>.rows.tsv`, `.residuals.tsv`,
//! `.files.tsv`) and Kythe entries for a list of C++ translation units, with
//! [`ruff_cpp_spo::codegraph`]. `lance-graph-codegraph` opens the store
//! directory as it opens a `ruff_charon` one.
//!
//! Env:
//!   `CG_FILES`      comma-separated translation units
//!   `CG_ARGS_FILE`  one clang argument per line (`-std=…`, `-I…`)
//!   `CG_CRATE`      the crate name the store files carry
//!   `CG_OUT`        the store directory
//!   `CG_STRIP`      a prefix removed from every file path (default empty)
//!   `CG_CORPUS`     the Kythe corpus name (default the crate name)
//!
//! ```sh
//! CG_FILES=src/search.cpp,src/position.cpp CG_ARGS_FILE=args.txt CG_CRATE=stockfish \
//!   CG_OUT=/tmp/store CG_STRIP=/path/to/Stockfish/ LIBCLANG_PATH=/usr/lib/llvm-18/lib \
//!   cargo run -p ruff_cpp_spo --features libclang --example harvest_codegraph
//! ```

#![expect(
    clippy::print_stderr,
    reason = "store-writing CLI example (mirrors harvest_network)"
)]

use std::path::Path;

use ruff_cpp_spo::codegraph::{kythe_entries, relations, write_store};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let var = |k: &str| std::env::var(k).map_err(|_| format!("{k} is not set"));
    let files = var("CG_FILES")?;
    let args: Vec<String> = std::fs::read_to_string(var("CG_ARGS_FILE")?)?
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(str::to_owned)
        .collect();
    let krate = var("CG_CRATE")?;
    let out = var("CG_OUT")?;
    let strip = std::env::var("CG_STRIP").unwrap_or_default();
    let corpus = std::env::var("CG_CORPUS").unwrap_or_else(|_| krate.clone());

    let mut units = Vec::new();
    let mut kythe = String::new();
    for f in files.split(',').filter(|f| !f.is_empty()) {
        let u = relations(Path::new(f), &args, &strip)?;
        let r = u.receipt;
        eprintln!(
            "{}: harvested {} represented {} residual {} diagnostics {}",
            u.file,
            r.harvested,
            r.represented,
            r.residual,
            u.diagnostics.len()
        );
        for d in &u.diagnostics {
            eprintln!("  {d}");
        }
        for line in kythe_entries(&u, &corpus) {
            kythe.push_str(&line);
            kythe.push('\n');
        }
        units.push(u);
    }
    let receipt = write_store(Path::new(&out), &krate, &units)?;
    std::fs::write(Path::new(&out).join(format!("{krate}.kythe.json")), kythe)?;
    eprintln!(
        "{krate}: harvested {} represented {} residual {} -> {out}",
        receipt.harvested, receipt.represented, receipt.residual
    );
    Ok(())
}
