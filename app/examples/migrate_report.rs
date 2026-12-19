//! CLI wrapper around [`app::migration::migrate_legacy_file`].
//!
//! Usage: `cargo run -p app --example migrate_report -- [--verbose] <source> <destination>`
//!
//! Migrates an unversioned legacy account file to schema v2 and prints a
//! human-readable migration report. The default output never prints
//! transaction descriptions (counts, dollar amounts, envelope ids/names and
//! warning counts by code only); `--verbose` appends one compact line per
//! warning, which may include descriptions. Exits non-zero on any error.
//! Refuses to run when source and destination are the same file. Never
//! touches the live account file: point it at a sanitized copy.

use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let verbose = args.iter().any(|a| a == "--verbose");
    let positional: Vec<String> = args
        .into_iter()
        .filter(|a| a != "--verbose")
        .collect();
    if positional.len() != 2 {
        eprintln!("usage: migrate_report [--verbose] <source> <destination>");
        return ExitCode::from(2);
    }
    let source = std::path::PathBuf::from(&positional[0]);
    let destination = std::path::PathBuf::from(&positional[1]);

    // Refuse source == destination up front (canonicalize best-effort: if
    // canonicalization fails we still compare the raw paths).
    let canon = |p: &std::path::Path| {
        std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
    };
    if canon(&source) == canon(&destination) {
        eprintln!("error: source and destination are the same file");
        return ExitCode::FAILURE;
    }

    match app::migration::migrate_legacy_file(&source, &destination, false) {
        Ok(report) => {
            println!("{}", report.render(verbose));
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}
