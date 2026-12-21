//! Integration tests that run the real `docpack` binary.

use std::process::Command;

#[test]
fn prints_version() {
    // Cargo builds the binary and tells the test where it is.
    let output = Command::new(env!("CARGO_BIN_EXE_docpack"))
        .arg("--version")
        .output()
        .expect("failed to run docpack");

    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).expect("stdout is not UTF-8");
    assert_eq!(
        stdout.trim(),
        format!("docpack {}", env!("CARGO_PKG_VERSION"))
    );
}
