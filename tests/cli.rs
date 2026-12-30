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
    assert!(
        error.contains("missing llvm-profdata for LLVM [11, 23]"),
        "{error}"
    );
}

/// Installed `llvm-profdata` majors, from `--list`. Tests that need real LLVM
/// binaries use this to exercise whatever is present rather than demanding the
/// full 11–23 matrix.
fn available_majors() -> Vec<u8> {
    let output = Command::new(TOOL)
        .arg("--list")
        .output()
        .expect("list tools");
    assert!(output.status.success());
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            if fields.next()? != "LLVM" {
                return None;
            }
            let major = fields.next()?.parse().ok()?;
            match fields.next()? {
                "missing" => None,
                _ => Some(major),
            }
        })
        .collect()
}

/// More cases must not accumulate more files or overwrite a previous run.
/// Exercise the CLI's version selection against real LLVM binaries.
#[test]
fn bounded_matrix_output() {
    let majors = available_majors();
    if majors.is_empty() {
        eprintln!("skipping bounded_matrix_output: no llvm-profdata installed");
        return;
    }
    let root = tempfile::tempdir().expect("output directory");
    let save = root.path().join("examples");
    let llvm = majors
        .iter()
        .map(u8::to_string)
        .collect::<Vec<_>>()
        .join(",");
    let mut command = Command::new(TOOL);
    command
        .arg("--llvm")
        .arg(&llvm)
        .args([
            "--level",
            "front-end",
            "--cases",
            "3",
            "--seed",
            "42",
            "--save",
        ])
        .arg(&save);
    let output = command.output().expect("run CLI");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    for major in &majors {
        let dir = save.join(format!("llvm-{major}"));
        assert_eq!(fs::read_dir(&dir).expect("saved case").count(), 6);
        for format in ["profraw", "profdata", "proftext"] {
            let case = dir.join(format!("case.{format}"));
            assert!(fs::metadata(case).expect("profile").len() > 0);
            let export = dir.join(format!("case.{format}.llvm.txt"));
            assert!(fs::metadata(export).expect("LLVM export").len() > 0);
        }
    }
    assert_eq!(fs::read_dir(&save).expect("matrix").count(), majors.len());
    let second = command.output().expect("rerun CLI");
    assert!(!second.status.success());
    assert!(String::from_utf8_lossy(&second.stderr).contains("creating"));
}
