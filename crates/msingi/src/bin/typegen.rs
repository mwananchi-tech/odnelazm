//! `msingi-typegen`: writes the TypeScript bindings for the raw_json
//! contract into a directory.
//!
//! The same output `cargo test` produces in `crates/msingi/bindings/`,
//! callable directly, so Bunge Hub can regenerate its copy from source
//! without a local msingi checkout:
//!
//! ```bash
//! cargo install --git https://github.com/mwananchi-tech/msingi --bin msingi-typegen
//! msingi-typegen ../bunge-hub/app/types/generated
//! ```
//!
//! Dependencies of `HansardSitting` (sections, subsections, contributions,
//! the house enum) export alongside it.

use msingi::HansardSitting;
use ts_rs::TS;

fn main() {
    let out_dir = std::env::args().nth(1).unwrap_or_else(|| "bindings".into());
    if let Err(error) = HansardSitting::export_all_to(&out_dir) {
        eprintln!("failed to export bindings: {error}");
        std::process::exit(1);
    }
    println!("TypeScript bindings written to {out_dir}");
}
