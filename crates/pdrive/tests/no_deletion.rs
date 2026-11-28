//! Nothing in pdrive's production code deletes nor truncates a file outside `.pdrive/tmp/`
//! (ticket 013): every call that could is found by reading the sources, and each one must sit in
//! one of the functions below, which only reach pdrive's own files.

#![cfg(test)]

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// What can destroy data on the disk.
const DESTRUCTIVE: [&str; 8] = [
    "remove_file",
    "remove_dir",
    "unlinkat",
    "unlink(",
    "rmdir",
    "truncate(true)",
    "OFlags::TRUNC",
    "set_len(",
];

/// The only functions allowed to call them, and what each may reach.
const ALLOWED: [(&str, &str, &str); 4] = [
    // `.pdrive/tmp/` only: through its descriptor.
    (
        "local/fs.rs",
        "remove_temporary",
        "unlinkat(&self.temporaries,",
    ),
    // The `.trashinfo` the same call just created with `O_EXCL`.
    (
        "local/trash.rs",
        "release_reservation",
        "unlinkat(&self.info,",
    ),
    // The part file of `pdrive get`, created with `O_EXCL` by the same process.
    ("local/mod.rs", "remove_part", "std::fs::remove_file(path)"),
    // The daemon's control socket, only if it is a socket (ticket 018), in
    // `$XDG_RUNTIME_DIR/pdrive/`.
    ("ipc.rs", "remove_socket", "std::fs::remove_file(path)"),
];

fn sources(folder: &Path, found: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            sources(&path, found);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            found.push(path);
        }
    }
}

/// The production part of a source file: what comes before its test module.
fn production(text: &str) -> &str {
    text.find("#[cfg(test)]\nmod tests")
        .map_or(text, |end| &text[..end])
}

/// The name of the function a line (by index) belongs to.
fn enclosing_function(lines: &[&str], index: usize) -> String {
    lines[..=index]
        .iter()
        .rev()
        .find_map(|line| {
            let after = line.split("fn ").nth(1)?;
            let trimmed = line.trim_start();
            if trimmed.starts_with("//") {
                return None;
            }
            Some(
                after
                    .chars()
                    .take_while(|character| character.is_alphanumeric() || *character == '_')
                    .collect::<String>(),
            )
        })
        .unwrap_or_default()
}

#[test]
fn nothing_is_deleted_outside_pdrives_own_temporary_files() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    sources(&root, &mut files);
    assert!(files.len() >= 5, "the sources were not found");
    let mut sites = BTreeSet::new();
    for file in &files {
        let text = std::fs::read_to_string(file).unwrap();
        let relative = file
            .strip_prefix(&root)
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned();
        let lines: Vec<&str> = production(&text).lines().collect();
        // Importing a function is not calling it; any other mention (a call, a function passed
        // as a value) counts.
        let mut in_use = false;
        for (index, line) in lines.iter().enumerate() {
            let trimmed = line.trim_start();
            if trimmed.starts_with("use ") || trimmed.starts_with("pub use ") {
                in_use = true;
            }
            if in_use {
                in_use = !line.contains(';');
                continue;
            }
            if trimmed.starts_with("//") {
                continue;
            }
            if DESTRUCTIVE.iter().any(|call| line.contains(call)) {
                sites.insert((
                    relative.clone(),
                    enclosing_function(&lines, index),
                    line.trim().to_owned(),
                ));
            }
        }
    }
    let functions: BTreeSet<(String, String)> = sites
        .iter()
        .map(|(file, function, _)| (file.clone(), function.clone()))
        .collect();
    let allowed: BTreeSet<(String, String)> = ALLOWED
        .iter()
        .map(|(file, function, _)| ((*file).to_owned(), (*function).to_owned()))
        .collect();
    assert_eq!(
        functions, allowed,
        "destructive calls outside the allowed functions (or an allowed one gone): {sites:#?}"
    );
    for (file, function, call) in ALLOWED {
        assert!(
            sites
                .iter()
                .any(|(f, g, line)| f == file && g == function && line.contains(call)),
            "{file}: {function} must only reach {call}: {sites:#?}"
        );
        assert_eq!(
            sites
                .iter()
                .filter(|(f, g, _)| f == file && g == function)
                .count(),
            1,
            "{file}: {function} holds more than one destructive call"
        );
    }
}
