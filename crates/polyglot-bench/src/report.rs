//! `polyglot-bench report`: aggregate `.respondami.results.json` files.
//!
//! Groups results by the full experiment identity (provider, model,
//! mode, seed, tries, wall budget, base URL, context window, and
//! thinking level) with per-language breakdowns and a provenance
//! header. Corrupt result files are warned about and skipped; the
//! report fails only when no valid results exist.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result};
use serde::Serialize;
use walkdir::WalkDir;

use crate::results::{ExerciseResult, load_result, write_atomic};

/// Pass-rate summary for one experiment group, keyed by provider,
/// model, mode, seed, and the configured retry/wall/base-url
/// parameters so distinct experiments are never blended.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct GroupSummary {
    pub provider: String,
    pub model: String,
    pub mode: String,
    /// Shuffle seed: different seeds are different runs, not one group.
    pub seed: u64,
    /// Configured maximum tries per exercise.
    pub max_tries: u32,
    /// Configured per-exercise wall-clock budget in minutes.
    pub wall_min: u64,
    /// Configured model-server base URL.
    pub base_url: String,
    /// Configured context window (`None` uses the provider default).
    pub context_window: Option<u32>,
    /// Configured thinking level token.
    pub thinking_level: String,
    pub total: usize,
    pub passed: usize,
    pub pass_rate: f64,
    /// Passed/total per language within the group.
    pub by_language: BTreeMap<String, (usize, usize)>,
}

/// Aggregate view over every valid result file in a run directory.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Report {
    pub generated_from: String,
    /// Provenance: commits and seed from the results when uniform;
    /// `"mixed"` / `None` when a directory holds results from several runs.
    pub commits: crate::results::Commits,
    pub seed: Option<u64>,
    pub total: usize,
    pub passed: usize,
    pub pass_rate: f64,
    pub groups: Vec<GroupSummary>,
    pub results: Vec<ExerciseResult>,
}

/// Grouping key for report aggregation: the experiment identity of
/// one run, so results from different configurations never blend.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct GroupKey {
    provider: String,
    model: String,
    mode: String,
    seed: u64,
    max_tries: u32,
    wall_min: u64,
    base_url: String,
    context_window: Option<u32>,
    thinking_level: String,
}

impl Report {
    /// Build a report from already-loaded results.
    #[must_use]
    pub fn from_results(results: Vec<ExerciseResult>) -> Self {
        let total = results.len();
        let passed = results.iter().filter(|result| result.passed).count();
        let mut grouped: BTreeMap<GroupKey, Vec<&ExerciseResult>> = BTreeMap::new();
        for result in &results {
            grouped
                .entry(GroupKey {
                    provider: result.provider.clone(),
                    model: result.model.clone(),
                    mode: result.mode.clone(),
                    seed: result.seed,
                    max_tries: result.max_tries,
                    wall_min: result.wall_min,
                    base_url: result.base_url.clone(),
                    context_window: result.context_window,
                    thinking_level: result.thinking_level.clone(),
                })
                .or_default()
                .push(result);
        }
        let groups = grouped
            .into_iter()
            .map(|(key, members)| {
                let GroupKey {
                    provider,
                    model,
                    mode,
                    seed,
                    max_tries,
                    wall_min,
                    base_url,
                    context_window,
                    thinking_level,
                } = key;
                let group_total = members.len();
                let group_passed = members.iter().filter(|r| r.passed).count();
                let mut by_language: BTreeMap<String, (usize, usize)> = BTreeMap::new();
                for member in &members {
                    let entry = by_language.entry(member.language.clone()).or_default();
                    entry.1 += 1;
                    if member.passed {
                        entry.0 += 1;
                    }
                }
                GroupSummary {
                    provider,
                    model,
                    mode,
                    seed,
                    max_tries,
                    wall_min,
                    base_url,
                    context_window,
                    thinking_level,
                    total: group_total,
                    passed: group_passed,
                    pass_rate: rate(group_passed, group_total),
                    by_language,
                }
            })
            .collect();
        let uniform = results
            .windows(2)
            .all(|pair| pair[0].commits == pair[1].commits && pair[0].seed == pair[1].seed);
        Self {
            generated_from: "polyglot-bench report".to_string(),
            commits: if uniform {
                results.first().map_or_else(
                    || crate::results::Commits {
                        respondami: "unknown".to_string(),
                        bench: "unknown".to_string(),
                    },
                    |first| first.commits.clone(),
                )
            } else {
                crate::results::Commits {
                    respondami: "mixed".to_string(),
                    bench: "mixed".to_string(),
                }
            },
            seed: if uniform {
                results.first().map(|first| first.seed)
            } else {
                None
            },
            total,
            passed,
            pass_rate: rate(passed, total),
            groups,
            results,
        }
    }

    /// Render the Markdown summary.
    #[must_use]
    pub fn to_markdown(&self) -> String {
        let mut out = String::new();
        out.push_str("# Polyglot benchmark report\n\n");
        out.push_str(&format!(
            "Respondami commit: `{}`\n\nBench commit: `{}`\n\n",
            escape_md(&self.commits.respondami),
            escape_md(&self.commits.bench)
        ));
        if let Some(seed) = self.seed {
            out.push_str(&format!("Seed: `{seed}`\n\n"));
        }
        out.push_str(&format!(
            "Total: {} exercises, {} passed ({:.1}%)\n\n",
            self.total,
            self.passed,
            self.pass_rate * 100.0
        ));
        out.push_str("| Provider | Model | Mode | Seed | Tries | Wall (min) | Base URL | Context | Thinking | Passed | Total | Pass rate |\n");
        out.push_str("|----------|-------|------|------|-------|-----------|----------|---------|----------|--------|-------|-----------|\n");
        for group in &self.groups {
            out.push_str(&format!(
                "| {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {:.1}% |\n",
                escape_md(&group.provider),
                escape_md(&group.model),
                escape_md(&group.mode),
                group.seed,
                group.max_tries,
                group.wall_min,
                escape_md(&group.base_url),
                group
                    .context_window
                    .map_or_else(|| "-".to_string(), |window| window.to_string()),
                escape_md(&group.thinking_level),
                group.passed,
                group.total,
                group.pass_rate * 100.0
            ));
        }
        for group in &self.groups {
            // Heading carries the full experiment identity: groups
            // differing only in tries/wall/context/thinking must
            // not share a heading.
            out.push_str(&format!(
                "\n## {} / {} / {} / seed {} / tries {} / wall {}m / ctx {} / thinking {} / base_url {}\n\n",
                escape_md(&group.provider),
                escape_md(&group.model),
                escape_md(&group.mode),
                group.seed,
                group.max_tries,
                group.wall_min,
                group
                    .context_window
                    .map_or_else(|| "-".to_string(), |w| w.to_string()),
                escape_md(&group.thinking_level),
                escape_md(&group.base_url)
            ));
            out.push_str("| Language | Passed | Total |\n");
            out.push_str("|----------|--------|-------|\n");
            for (language, (passed, total)) in &group.by_language {
                out.push_str(&format!(
                    "| {} | {passed} | {total} |\n",
                    escape_md(language)
                ));
            }
        }
        out
    }
}

fn rate(passed: usize, total: usize) -> f64 {
    if total == 0 {
        0.0
    } else {
        passed as f64 / total as f64
    }
}

/// Escape a value for interpolation into a Markdown table cell or heading:
/// `|` would split a column and newlines would break the row.
fn escape_md(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '|' => out.push_str("\\|"),
            '`' => out.push_str("\\`"),
            '*' => out.push_str("\\*"),
            '_' => out.push_str("\\_"),
            '\\' => out.push_str("\\\\"),
            '\n' | '\r' => out.push(' '),
            _ => out.push(ch),
        }
    }
    out
}

/// Load every valid result file at canonical depth-3 locations.
///
/// Scans only `<run_dir>/<language>/<name>/.respondami.results.json`,
/// keeping files planted by the agent under `work/` or `score/` out of
/// the aggregated report.
///
/// # Errors
///
/// Returns an error when no valid result files exist under `run_dir`.
pub fn load_results(run_dir: &Path) -> Result<Vec<ExerciseResult>> {
    let mut results = Vec::new();
    for entry in WalkDir::new(run_dir).max_depth(3) {
        let entry = match entry {
            Ok(entry) => entry,
            Err(e) => {
                eprintln!("polyglot-bench: skipping unreadable entry under run dir: {e}");
                continue;
            }
        };
        if entry.depth() != 3 || entry.file_name().to_string_lossy() != ".respondami.results.json" {
            continue;
        }
        match load_result(entry.path()) {
            Some(result) => {
                // The depth-3 scan locates results canonically, but a
                // misplaced or hand-edited file must not be aggregated
                // under an identity its path does not support.
                let matches_path = entry
                    .path()
                    .parent()
                    .and_then(|parent| parent.parent())
                    .and_then(|language_dir| language_dir.file_name())
                    .and_then(|name| name.to_str())
                    .is_some_and(|language| language == result.language)
                    && entry
                        .path()
                        .parent()
                        .and_then(|parent| parent.file_name())
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| name == result.name);
                if matches_path {
                    results.push(result);
                } else {
                    eprintln!(
                        "polyglot-bench: skipping result file {} whose stored identity does not match its path",
                        entry.path().display()
                    );
                }
            }
            None => eprintln!(
                "polyglot-bench: skipping corrupt result file {}",
                entry.path().display()
            ),
        }
    }
    results.sort_by(|a, b| a.exercise.cmp(&b.exercise));
    if results.is_empty() {
        anyhow::bail!(
            "no valid .respondami.results.json files under {}",
            run_dir.display()
        );
    }
    Ok(results)
}

/// Generate `report.md` and `report.json` in `run_dir`.
///
/// Each file is written atomically, but the pair is not
/// transactional: a failure writing either file removes both, so
/// a partial pair is never left behind.
///
/// # Errors
///
/// Returns an error when no valid result files exist under `run_dir` or
/// the report files cannot be written.
pub fn write_report(run_dir: &Path) -> Result<Report> {
    let results = load_results(run_dir)?;
    let report = Report::from_results(results);
    // Serialize before writing either file, so a serialization
    // failure cannot leave a fresh report.md beside a stale
    // report.json.
    let json = serde_json::to_string_pretty(&report).context("serializing report")?;
    let md_write = write_atomic(
        &run_dir.join("report.md"),
        &report.to_markdown(),
        "report.md",
    );
    if md_write.is_err() {
        // Never leave a stale report.md or report.json behind: a
        // failed write means this report does not exist, and a
        // previous run's half must not linger beside it.
        let _ = std::fs::remove_file(run_dir.join("report.md"));
        let _ = std::fs::remove_file(run_dir.join("report.json"));
    }
    md_write?;
    let json_write = write_atomic(&run_dir.join("report.json"), &json, "report.json");
    if json_write.is_err() {
        // Never leave a fresh report.md beside a stale report.json;
        // remove both halves so a failed report leaves no report
        // artifacts behind.
        let _ = std::fs::remove_file(run_dir.join("report.md"));
        let _ = std::fs::remove_file(run_dir.join("report.json"));
    }
    json_write?;
    Ok(report)
}
