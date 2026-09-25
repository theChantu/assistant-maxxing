use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    process::ExitCode,
};

use anyhow::{Context, Result, bail};
use assistant_maxxing::evaluation::{
    EvaluationDimension, EvaluationReport, EvaluationResults, EvaluationSuite, evaluate,
};
use clap::Parser;
use serde::de::DeserializeOwned;

const MAX_INPUT_BYTES: u64 = 2 * 1024 * 1024;

#[derive(Debug, Parser)]
#[command(
    name = "assistant-eval",
    version,
    about = "Score recorded assistant behavior against a deterministic evaluation suite"
)]
struct Args {
    /// JSON evaluation suite containing prompts and expected behavior.
    #[arg(long, default_value = "evals/core-suite.json")]
    suite: PathBuf,

    /// JSON observations produced by the assistant or a reference run.
    #[arg(long)]
    results: PathBuf,

    /// Emit the complete machine-readable report as JSON.
    #[arg(long)]
    json: bool,
}

fn main() -> ExitCode {
    match run(Args::parse()) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(error) => {
            eprintln!("error: {error:#}");
            ExitCode::from(2)
        }
    }
}

fn run(args: Args) -> Result<bool> {
    let suite: EvaluationSuite = read_json(&args.suite)?;
    let results: EvaluationResults = read_json(&args.results)?;
    let report = evaluate(&suite, &results)?;
    let stdout = io::stdout();
    let mut output = stdout.lock();
    if args.json {
        serde_json::to_writer_pretty(&mut output, &report)
            .context("failed to serialize evaluation report")?;
        writeln!(output).context("failed to write evaluation report")?;
    } else {
        write_summary(&report, &mut output)?;
    }
    Ok(report.passed)
}

fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T> {
    let metadata =
        fs::metadata(path).with_context(|| format!("failed to inspect {}", path.display()))?;
    if metadata.len() > MAX_INPUT_BYTES {
        bail!(
            "{} exceeds the {} byte input limit",
            path.display(),
            MAX_INPUT_BYTES
        );
    }
    let bytes = fs::read(path).with_context(|| format!("failed to read {}", path.display()))?;
    serde_json::from_slice(&bytes).with_context(|| format!("failed to parse {}", path.display()))
}

fn write_summary(report: &EvaluationReport, output: &mut dyn Write) -> Result<()> {
    writeln!(
        output,
        "{}: {}/{} cases passed ({:.1}%)",
        if report.passed { "PASS" } else { "FAIL" },
        report.passed_cases,
        report.total_cases,
        report.score * 100.0
    )?;
    for dimension in [
        EvaluationDimension::Memory,
        EvaluationDimension::ToolUse,
        EvaluationDimension::RoutineAction,
        EvaluationDimension::Proactivity,
        EvaluationDimension::Tone,
    ] {
        if let Some(result) = report.dimensions.get(&dimension) {
            writeln!(
                output,
                "  {dimension:?}: {}/{} ({:.1}%)",
                result.passed_cases,
                result.total_cases,
                result.score * 100.0
            )?;
        }
    }
    for case in report.cases.iter().filter(|case| !case.passed) {
        writeln!(output, "  {}:", case.id)?;
        for failure in &case.failures {
            writeln!(output, "    - {failure}")?;
        }
    }
    Ok(())
}
