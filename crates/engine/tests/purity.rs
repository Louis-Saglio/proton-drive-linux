//! `pdrive-engine` stays pure (CLAUDE.md, `DEVELOPER_GUIDE` § Crates and repository map): no I/O,
//! no clock, no randomness, no production dependency. Checked on the sources, so that a slip fails
//! the gate.

#![cfg(test)]

use std::fs;
use std::path::Path;

const FORBIDDEN: &[&str] = &[
    "std::fs",
    "std::net",
    "std::io",
    "std::env",
    "std::process",
    "std::thread",
    "std::time",
    "SystemTime",
    "Instant",
    "println!",
    "eprintln!",
    "unsafe",
];

#[test]
fn the_engine_sources_do_no_io() {
    let sources = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut checked = 0;
    for entry in fs::read_dir(&sources).unwrap() {
        let path = entry.unwrap().path();
        let text = fs::read_to_string(&path).unwrap();
        for forbidden in FORBIDDEN {
            assert!(
                !text.contains(forbidden),
                "{} uses {forbidden}",
                path.display()
            );
        }
        checked += 1;
    }
    assert!(checked >= 6, "all the engine's modules are checked");
}

#[test]
fn the_engine_has_no_production_dependency() {
    let manifest =
        fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml")).unwrap();
    let dependencies = manifest
        .split("[dependencies]")
        .nth(1)
        .map(|section| section.split('[').next().unwrap_or("").trim().to_owned());
    assert!(
        dependencies.is_none_or(|section| section.is_empty()),
        "pdrive-engine must not depend on anything: {manifest}"
    );
}
