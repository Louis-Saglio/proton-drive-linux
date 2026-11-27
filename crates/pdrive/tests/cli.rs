//! Runs the real binary, the way a user or a systemd unit would.

use std::process::Command;

#[test]
fn binary_prints_its_version() {
    let output = Command::new(env!("CARGO_BIN_EXE_pdrive"))
        .arg("--version")
        .output()
        .unwrap();

    assert!(output.status.success());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        format!("pdrive {}\n", env!("CARGO_PKG_VERSION"))
    );
}

#[test]
fn binary_exits_with_2_on_unknown_command() {
    let output = Command::new(env!("CARGO_BIN_EXE_pdrive"))
        .arg("frobnicate")
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(2));
}
