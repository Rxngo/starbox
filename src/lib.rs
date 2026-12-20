//! StarYard as a library, so the desktop app can embed the same server
//! and UI the CLI binary serves. The implementation lives in main.rs and
//! is included verbatim; `serve` is the public entry point.
include!("main.rs");
