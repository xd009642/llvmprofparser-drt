use crate::profile::Profile;
use anyhow::{Context, Result, ensure};
use std::{
    collections::BTreeMap,
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};

pub const SUPPORTED: std::ops::RangeInclusive<u8> = 11..=23;

fn probe(path: &Path) -> Result<u8> {
    // Older llvm-profdata only understands --version after the subcommand.
    let output = Command::new(path).args(["merge", "--version"]).output()?;
    ensure!(output.status.success(), "merge --version failed");
    let stdout = std::str::from_utf8(&output.stdout)?;
    let (_, version) = stdout
        .split_once("LLVM version ")
        .context("no LLVM version in output")?;
    Ok(version
        .split('.')
        .next()
        .context("missing LLVM major")?
        .parse()?)
}

pub fn discover(explicit: &[PathBuf]) -> Result<BTreeMap<u8, PathBuf>> {
    let mut tools = BTreeMap::new();
    for path in explicit {
        let major = probe(path).with_context(|| format!("probing {}", path.display()))?;
        ensure!(SUPPORTED.contains(&major), "unsupported LLVM {major}");
        ensure!(
            tools.insert(major, path.clone()).is_none(),
            "two explicit tools for LLVM {major}"
        );
    }

    let mut candidates: Vec<_> = SUPPORTED
        .map(|n| PathBuf::from(format!("llvm-profdata-{n}")))
        .collect();
    candidates.push("llvm-profdata".into());
    candidates.extend(rustup_tools()?);
    for path in candidates {
        if let Ok(major) = probe(&path)
            && SUPPORTED.contains(&major)
        {
            tools.entry(major).or_insert(path);
        }
    }
    Ok(tools)
}

fn rustup_tools() -> Result<Vec<PathBuf>> {
    let mut installed = Vec::new();
    let rustup = env::var_os("RUSTUP_HOME")
        .map(PathBuf::from)
        .or_else(|| env::home_dir().map(|h| h.join(".rustup")));
    if let Some(root) = rustup {
        let toolchains = root.join("toolchains");
        if !toolchains.is_dir() {
            return Ok(installed);
        }
        for dir in fs::read_dir(toolchains)? {
            let rustlib = dir?.path().join("lib/rustlib");
            if !rustlib.is_dir() {
                continue;
            }
            for host in fs::read_dir(rustlib)? {
                let path = host?.path().join("bin/llvm-profdata");
                if path.is_file() {
                    installed.push(path);
                }
            }
        }
        installed.sort();
    }
    Ok(installed)
}

pub struct Llvm<'a> {
    pub binary: &'a Path,
    pub major: u8,
}

impl Llvm<'_> {
    pub(crate) fn merge(&self, inputs: &[&Path], output: &Path, format: &str) -> Result<()> {
        // LLVM 11 needs a real output file even for -text, and the indexed
        // writer seeks back to patch the header on all versions.
        let result = Command::new(self.binary)
            .args(["merge", "-num-threads=1", format, "-o"])
            .arg(output)
            .args(inputs)
            .output()
            .with_context(|| format!("running {}", self.binary.display()))?;
        ensure!(
            result.status.success() && result.stderr.is_empty(),
            "LLVM {} merge {format} {} ({}): {}",
            self.major,
            inputs
                .iter()
                .map(|path| path.display().to_string())
                .collect::<Vec<_>>()
                .join(", "),
            result.status,
            String::from_utf8_lossy(&result.stderr)
        );
        Ok(())
    }

    pub fn write_indexed(&self, text: &Path, indexed: &Path) -> Result<()> {
        self.merge(&[text], indexed, "-binary")
    }

    /// The `llvm-cov` shipped next to this `llvm-profdata`, when present. Its
    /// export is the coverage-mapping oracle.
    pub fn cov(&self) -> Option<PathBuf> {
        let name = self.binary.file_name()?.to_str()?;
        let cov_name = name.replace("profdata", "cov");
        let sibling = self.binary.with_file_name(&cov_name);
        if sibling.is_file() {
            return Some(sibling);
        }
        // Discovered tools can be bare names resolved through PATH.
        std::env::var_os("PATH").and_then(|path| {
            std::env::split_paths(&path)
                .map(|dir| dir.join(&cov_name))
                .find(|candidate| candidate.is_file())
        })
    }

    pub fn read(&self, path: &Path, scratch: &Path) -> Result<Profile> {
        self.merge(&[path], scratch, "-text")?;
        Profile::from_llvm(&fs::read_to_string(scratch)?)
    }
}
