use std::{fs, process::Command};

const TOOL: &str = env!("CARGO_BIN_EXE_llvmprofparser-drt");

/// A requested but missing LLVM must not turn a matrix run into a silent pass.
#[test]
fn absent_tools_fail_before_generation() {
    let empty = tempfile::tempdir().expect("empty tool paths");
    let output = Command::new(TOOL)
        .env("PATH", empty.path())
        .env("RUSTUP_HOME", empty.path())
        .args(["--llvm", "11,23"])
        .output()
        .expect("start tool");
    assert!(!output.status.success());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("missing llvm-profdata for LLVM [11, 23]"), "{error}");
}

/// More cases must not accumulate more files or overwrite a previous run.
/// Exercise the CLI's default version selection against real LLVM binaries.
#[test]
fn bounded_matrix_output() {
    let root = tempfile::tempdir().expect("output directory");
    let save = root.path().join("examples");
    let mut command = Command::new(TOOL);
    command.args(["--level", "front-end", "--cases", "3", "--seed", "42", "--save"]).arg(&save);
    let output = command.output().expect("run CLI");
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    for major in 11..=23 {
        let dir = save.join(format!("llvm-{major}"));
        assert_eq!(fs::read_dir(&dir).expect("saved case").count(), 6);
        for format in ["profraw", "profdata", "proftext"] {
            let case = dir.join(format!("case.{format}"));
            assert!(fs::metadata(case).expect("profile").len() > 0);
            let export = dir.join(format!("case.{format}.llvm.txt"));
            assert!(fs::metadata(export).expect("LLVM export").len() > 0);
        }
    }
    assert_eq!(fs::read_dir(&save).expect("matrix").count(), 13);
    let second = command.output().expect("rerun CLI");
    assert!(!second.status.success());
    assert!(String::from_utf8_lossy(&second.stderr).contains("creating"));
}
