mod covmap;
mod generate;
mod llvm;
mod profile;
mod raw;

use anyhow::{Context, Result, ensure};
use clap::Parser;
use covmap::{CoverageModel, RegionKind};
use generate::Scenario;
use hegel::{Hegel, Phase, Settings};
use llvm::{Llvm, SUPPORTED};
use profile::{Level, Profile};
use raw::Layout;
use std::{
    collections::BTreeMap,
    fs,
    num::NonZeroU64,
    panic,
    path::{Path, PathBuf},
    process::Command,
};

/// Differentially test llvm-profparser against installed LLVM tools.
#[derive(Parser)]
struct Args {
    /// Print available and missing llvm-profdata versions.
    #[arg(long)]
    list: bool,
    /// LLVM majors to require (default all supported, 11 through 23).
    #[arg(long, value_delimiter = ',', value_parser = clap::value_parser!(u8).range(11..=23))]
    llvm: Vec<u8>,
    /// Prefer this llvm-profdata executable (repeatable, version auto-detected).
    #[arg(long)]
    profdata: Vec<PathBuf>,
    /// Number of generated profiles per LLVM major.
    #[arg(long, default_value = "100")]
    cases: NonZeroU64,
    /// Reuse the same Hegel generation seed.
    #[arg(long)]
    seed: Option<u64>,
    /// Report the first failing input without minimizing it.
    #[arg(long)]
    no_shrink: bool,
    /// Replay a Hegel blob with the same --llvm, --scenario and --level.
    #[arg(long)]
    replay: Option<String>,
    #[arg(long, value_enum, default_value_t)]
    scenario: Scenario,
    /// Restrict generation to one instrumentation level (default random).
    #[arg(long, value_enum)]
    level: Option<Level>,
    /// Generate and merge this many profiles per case (default checks single files).
    #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u64).range(1..=8))]
    inputs: u64,
    /// Generate coverage-mapping objects (and their profile) instead of instrumentation files.
    #[arg(long)]
    coverage: bool,
    /// Keep the last case per LLVM major under a new directory.
    #[arg(long)]
    save: Option<PathBuf>,
}

fn panic_message(payload: &(dyn std::any::Any + Send)) -> &str {
    if let Some(msg) = payload.downcast_ref::<String>() {
        msg
    } else if let Some(msg) = payload.downcast_ref::<&str>() {
        msg
    } else {
        "non-string panic"
    }
}

fn check_file(llvm: &Llvm, dir: &Path, filename: &str, model: &Profile) -> Result<()> {
    let input = dir.join(filename);
    let reference = llvm
        .read(&input, &dir.join(format!("{filename}.llvm.txt")))
        .context("reading with LLVM")?;
    model
        .compare(&reference)
        .context("LLVM disagrees with generated profile")?;
    let parsed = panic::catch_unwind(|| llvm_profparser::parse(&input))
        .map_err(|e| anyhow::anyhow!("llvm-profparser panicked: {}", panic_message(&*e)))?
        .context("reading with llvm-profparser")?;
    let actual = Profile::from_parser(&parsed).context("invalid llvm-profparser record")?;
    reference
        .compare(&actual)
        .context("llvm-profparser disagrees with LLVM")
}

fn check_case(llvm: &Llvm, dir: &Path, model: &Profile, layout: &Layout) -> Result<()> {
    let text = dir.join("case.proftext");
    fs::write(&text, model.proftext())?;
    fs::write(dir.join("case.profraw"), layout.profraw(llvm.major, model)?)?;
    llvm.write_indexed(&text, &dir.join("case.profdata"))?;

    let mut failures = Vec::new();
    for filename in ["case.proftext", "case.profdata", "case.profraw"] {
        if let Err(err) = check_file(llvm, dir, filename, model) {
            failures.push(format!("{filename}: {err:#}"));
        }
    }
    ensure!(failures.is_empty(), "{}", failures.join("\n"));
    Ok(())
}

/// Merge several generated profiles and compare LLVM's answer with
/// `llvm_profparser::merge_profiles`. Counter sums are kept well below the
/// saturation boundary, so any disagreement is structural.
fn check_merge(llvm: &Llvm, dir: &Path, profiles: &[Profile], layouts: &[Layout]) -> Result<()> {
    ensure!(
        profiles.len() == layouts.len(),
        "{} profiles but {} layouts",
        profiles.len(),
        layouts.len()
    );
    let mut raw = Vec::new();
    for (i, (profile, layout)) in profiles.iter().zip(layouts).enumerate() {
        let path = dir.join(format!("merge{i}.profraw"));
        fs::write(&path, layout.profraw(llvm.major, profile)?)?;
        raw.push(path);
    }
    let inputs: Vec<&Path> = raw.iter().map(PathBuf::as_path).collect();
    let merged = dir.join("merged.profdata");
    llvm.merge(&inputs, &merged, "-binary")?;
    let reference = llvm.read(&merged, &dir.join("merged.profdata.llvm.txt"))?;
    let parsed = panic::catch_unwind(|| llvm_profparser::merge_profiles(&inputs))
        .map_err(|e| anyhow::anyhow!("llvm-profparser panicked: {}", panic_message(&*e)))?
        .context("merging with llvm-profparser")?;
    let actual = Profile::from_parser(&parsed).context("invalid llvm-profparser record")?;
    reference
        .compare(&actual)
        .context("LLVM and llvm-profparser disagree on the merged profile")
}

/// Region counts `(function, line_start, column_start, line_end, column_end)`
/// from `llvm-cov export` over the generated object and profdata.
fn llvm_cov_counts(
    llvm: &Llvm,
    dir: &Path,
    text: &Path,
    object: &Path,
) -> Result<BTreeMap<(String, u64, u64, u64, u64), u64>> {
    let profdata = dir.join("coverage.profdata");
    llvm.write_indexed(text, &profdata)?;
    let export = llvm.cov().context("no llvm-cov next to llvm-profdata")?;
    let output = Command::new(&export)
        .args(["export", "-instr-profile"])
        .arg(&profdata)
        .arg(object)
        .output()
        .with_context(|| format!("running {}", export.display()))?;
    ensure!(
        output.status.success(),
        "llvm-cov export failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let json: serde_json::Value = serde_json::from_slice(&output.stdout)?;
    let mut counts = BTreeMap::new();
    for function in json["data"][0]["functions"]
        .as_array()
        .into_iter()
        .flatten()
    {
        let Some(name) = function["name"].as_str() else {
            continue;
        };
        for region in function["regions"].as_array().into_iter().flatten() {
            let values = region.as_array().context("region is not an array")?;
            let value = |i: usize| values.get(i).and_then(serde_json::Value::as_u64);
            if let (Some(ls), Some(cs), Some(le), Some(ce), Some(count)) =
                (value(0), value(1), value(2), value(3), value(4))
            {
                counts.insert((name.to_string(), ls, cs, le, ce), count);
            }
        }
    }
    Ok(counts)
}

/// Build a synthetic coverage-mapping object plus a profile and check the
/// parser's region counts against the generated model and `llvm-cov export`.
fn check_coverage(llvm: &Llvm, dir: &Path, profile: &Profile, model: &CoverageModel) -> Result<()> {
    let object = dir.join("coverage.o");
    fs::write(&object, model.object(profile)?)?;
    let text = dir.join("coverage.proftext");
    fs::write(&text, profile.proftext())?;

    let parsed = panic::catch_unwind(|| llvm_profparser::parse(&text))
        .map_err(|e| anyhow::anyhow!("llvm-profparser panicked: {}", panic_message(&*e)))?
        .context("parsing generated profile")?;
    let objects = [object.clone()];
    let report = llvm_profparser::CoverageMapping::new(&objects, &parsed, false)
        .context("loading coverage mapping")?
        .generate_report()
        .context("generating coverage report")?;

    // LLVM's export is the independent oracle, but older llvm-cov releases
    // crash inside LLVM on minimal synthetic objects, so it is only used where
    // it is reliable.
    let llvm_counts = if llvm.major >= 23 {
        Some(llvm_cov_counts(llvm, dir, &text, &object)?)
    } else {
        None
    };

    for function in &model.functions {
        // A regionless function never enters the report.
        if function.regions.is_empty() {
            continue;
        }
        let record = &profile.records[function.record];
        let path = Path::new(covmap::DIRECTORY).join(&model.files[function.file]);
        let file = report
            .files
            .get(&path)
            .with_context(|| format!("no coverage for {}", path.display()))?;
        for region in &function.regions {
            let location = llvm_profparser::SourceLocation {
                line_start: region.line_start as usize,
                line_end: region.line_end as usize,
                column_start: region.column_start as usize,
                column_end: region.column_end as usize,
            };
            let expected = function.evaluate(region.count, &record.counts);
            match region.kind {
                RegionKind::Code => {
                    let actual = file.hits.get(&location).copied().unwrap_or_default();
                    ensure!(
                        actual == expected as usize,
                        "{} region {location:?}: expected {expected}, got {actual}",
                        record.name
                    );
                }
                RegionKind::Branch => {
                    let branch = file
                        .branches
                        .iter()
                        .find(|branch| branch.loc == location)
                        .with_context(|| {
                            format!("no branch for {} at {location:?}", record.name)
                        })?;
                    ensure!(
                        branch.true_count == Some(expected),
                        "{} branch true {location:?}: expected {expected}, got {:?}",
                        record.name,
                        branch.true_count
                    );
                    let false_expected = function.evaluate(region.false_count, &record.counts);
                    ensure!(
                        branch.false_count == Some(false_expected),
                        "{} branch false {location:?}: expected {false_expected}, got {:?}",
                        record.name,
                        branch.false_count
                    );
                }
            }
            // The llvm-cov oracle only compares code regions for now.
            if matches!(region.kind, RegionKind::Code) {
                let key = (
                    record.name.clone(),
                    region.line_start,
                    region.column_start,
                    region.line_end,
                    region.column_end,
                );
                if let Some(counts) = &llvm_counts {
                    let observed = counts.get(&key).copied();
                    ensure!(
                        observed == Some(expected),
                        "llvm-cov {} region {location:?}: expected {expected}, got {observed:?}",
                        record.name
                    );
                }
            }
        }
    }
    Ok(())
}

fn run(llvm: &Llvm, args: &Args, seed: u64) -> Result<()> {
    let mut settings = Settings::new()
        .database(None)
        .seed(Some(seed))
        .test_cases(args.cases.get())
        .report_multiple_failures(false)
        .print_blob(true);
    if args.no_shrink {
        settings = settings.phases([Phase::Generate]);
    }
    let mut cases = 0;
    let mut last = None;
    let mut runner = Hegel::new(|tc| {
        // Fresh files prevent a failed merge from leaving a previous
        // case's indexed data next to the current text and raw files.
        let temp = match &args.save {
            Some(root) => tempfile::tempdir_in(root),
            None => tempfile::tempdir(),
        }
        .expect("create profile scratch directory");
        let dir = last.insert(temp);
        let checked = if args.coverage {
            let (profile, model) = generate::draw_coverage(&tc);
            check_coverage(llvm, dir.path(), &profile, &model)
                .map_err(|err| format!("LLVM {} coverage: {err:#}", llvm.major))
        } else if args.inputs == 1 {
            let (model, layout) = generate::draw(&tc, llvm.major, args.scenario, args.level);
            check_case(llvm, dir.path(), &model, &layout)
                .map_err(|err| format!("LLVM {} {layout:?}: {err:#}", llvm.major))
        } else {
            let (models, layouts) = generate::draw_merge(
                &tc,
                llvm.major,
                args.scenario,
                args.level,
                args.inputs as usize,
            );
            check_merge(llvm, dir.path(), &models, &layouts)
                .map_err(|err| format!("LLVM {} {layouts:?}: {err:#}", llvm.major))
        };
        if let Err(err) = checked {
            panic!("{err}");
        }
        cases += 1;
    })
    .settings(settings);
    if let Some(blob) = &args.replay {
        runner = runner.reproduce_failure(blob);
    }
    // Hegel reports a minimized failure by unwinding. Still exercise later
    // majors, and fail the overall process if any major failed.
    let result = panic::catch_unwind(panic::AssertUnwindSafe(|| runner.run()));
    if let (Some(root), Some(dir)) = (&args.save, last) {
        fs::rename(dir.path(), root.join(format!("llvm-{}", llvm.major)))?;
    }
    if let Err(payload) = result {
        anyhow::bail!("{}", panic_message(&*payload));
    }
    ensure!(cases > 0, "Hegel ran no cases");
    let files = if args.coverage {
        2
    } else if args.inputs == 1 {
        3
    } else {
        args.inputs + 1
    };
    println!(
        "LLVM {} passed {cases} cases ({} files)",
        llvm.major,
        cases * files
    );
    Ok(())
}

fn main() -> Result<()> {
    let args = Args::parse();
    let tools = llvm::discover(&args.profdata)?;
    let mut versions: Vec<_> = if args.llvm.is_empty() {
        SUPPORTED.collect()
    } else {
        args.llvm.clone()
    };
    versions.sort_unstable();
    versions.dedup();
    if args.list {
        for major in versions {
            if let Some(path) = tools.get(&major) {
                println!("LLVM {major}  {}", path.display());
            } else {
                println!("LLVM {major}  missing");
            }
        }
        return Ok(());
    }
    let missing: Vec<_> = versions.iter().filter(|v| !tools.contains_key(v)).collect();
    ensure!(
        missing.is_empty(),
        "missing llvm-profdata for LLVM {missing:?}. Use --profdata PATH or select versions with --llvm"
    );
    let seed = args
        .seed
        .unwrap_or_else(|| getrandom::u64().expect("OS random seed"));
    println!(
        "Hegel seed {seed}, scenario {:?}, level {:?}",
        args.scenario, args.level
    );
    if let Some(root) = &args.save {
        fs::create_dir(root).with_context(|| format!("creating {}", root.display()))?;
    }
    let mut failures = Vec::new();
    for major in versions {
        let llvm = Llvm {
            major,
            binary: &tools[&major],
        };
        if let Err(e) = run(&llvm, &args, seed) {
            eprintln!("LLVM {major} failed: {e:#}");
            failures.push(major);
        }
    }
    ensure!(
        failures.is_empty(),
        "failures on LLVM {failures:?}, seed {seed}"
    );
    Ok(())
}

#[cfg(test)]
mod tests;
