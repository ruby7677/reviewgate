use crate::adapters::{detect_adapters, run_adapter_lints};
use crate::ast;
use crate::config::Config;
use crate::diff::{
    DiffError, FileDiff, FileStatus, parse_unified_diff, read_diff_file, read_git_diff,
    read_git_show,
};
use crate::report::{DegradedFile, GateReport, Verdict};
use crate::shortcuts::{
    Finding, Language, ShortcutError, build_ignore_set, detect_language, scan_shortcuts_with_masks,
};
use crate::state::{GateState, RoundRecord, StateError};
use crate::triage::{Scope, TriageError, triage_files};
use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum GateError {
    #[error(transparent)]
    Diff(#[from] DiffError),
    #[error(transparent)]
    State(#[from] StateError),
    #[error(transparent)]
    Triage(#[from] TriageError),
    #[error(transparent)]
    Shortcut(#[from] ShortcutError),
}

#[derive(Debug, Default)]
pub struct EvaluateOptions {
    pub base: Option<String>,
    pub staged: bool,
    pub diff_file: Option<PathBuf>,
    pub scope_override: Vec<String>,
    pub force: bool,
    pub dry_run: bool,
    pub run_checks: bool,
    pub strict: bool,
}

pub fn evaluate(
    repo_root: &Path,
    config: &Config,
    opts: &EvaluateOptions,
) -> Result<GateReport, GateError> {
    let raw_diff = match &opts.diff_file {
        Some(path) => read_diff_file(path)?,
        None => read_git_diff(repo_root, opts.base.as_deref(), opts.staged)?,
    };

    let diff = parse_unified_diff(&raw_diff);
    let mut state = GateState::load(repo_root)?;
    let base_ref = opts.base.as_deref().unwrap_or("HEAD");
    let adapters = detect_adapters(repo_root, &config.adapters, base_ref);

    if diff.is_empty() {
        return Ok(GateReport {
            verdict: Verdict::Skip,
            summary: "No diff changes detected.".to_string(),
            diff_hash: diff.hash,
            round: state.round,
            max_rounds: config.max_rounds,
            total_added: 0,
            total_removed: 0,
            files: Vec::new(),
            findings: Vec::new(),
            adapters,
            check_results: Vec::new(),
            degraded: Vec::new(),
        });
    }

    if !opts.force && state.last_diff_hash.as_deref() == Some(diff.hash.as_str()) {
        return Ok(GateReport {
            verdict: Verdict::Skip,
            summary: format!(
                "Diff hash unchanged ({}) — skipping duplicate review round.",
                short_hash(&diff.hash)
            ),
            diff_hash: diff.hash,
            round: state.round,
            max_rounds: config.max_rounds,
            total_added: diff.total_added,
            total_removed: diff.total_removed,
            files: Vec::new(),
            findings: Vec::new(),
            adapters,
            check_results: Vec::new(),
            degraded: Vec::new(),
        });
    }

    let mut scope_cfg = config.scope.clone();
    if !opts.scope_override.is_empty() {
        scope_cfg.include = opts.scope_override.clone();
    }

    let files = triage_files(&diff.files, &scope_cfg, &config.risk)?;
    let (findings, degraded) = collect_findings(
        repo_root,
        &diff.files,
        base_ref,
        opts.staged,
        opts.diff_file.is_some(),
        &config.shortcuts,
    )?;
    let check_results = if opts.run_checks {
        run_adapter_lints(repo_root, &adapters)
    } else {
        Vec::new()
    };

    let out_of_scope_count = files
        .iter()
        .filter(|f| f.scope == Scope::OutOfScope)
        .count();
    let failed_checks = check_results
        .iter()
        .filter(|c| !c.passed && !c.skipped)
        .count();

    let next_round = state.round.saturating_add(1);
    let fail_oos = config.fail_on_out_of_scope || opts.strict;
    let fail_shortcuts = config.fail_on_shortcuts || opts.strict;

    let (verdict, summary) = if next_round > config.max_rounds {
        (
            Verdict::HumanHandoff,
            format!(
                "Round limit reached ({next_round}/{}) — stopping automated loop and handing off to human review.",
                config.max_rounds
            ),
        )
    } else if (fail_oos && out_of_scope_count > 0)
        || (fail_shortcuts && !findings.is_empty())
        || failed_checks > 0
    {
        (
            Verdict::Blocked,
            format!(
                "Blocked on round {next_round}/{}: {out_of_scope_count} out-of-scope, {} shortcut finding(s), {failed_checks} failed check(s).",
                config.max_rounds,
                findings.len()
            ),
        )
    } else {
        (
            Verdict::Proceed,
            format!(
                "Proceed to bounded cross-review (round {next_round}/{}) — {} file(s), {} shortcut finding(s), {out_of_scope_count} out-of-scope.",
                config.max_rounds,
                files.len(),
                findings.len()
            ),
        )
    };

    if !opts.dry_run {
        state.last_diff_hash = Some(diff.hash.clone());
        state.round = next_round;
        state.history.push(RoundRecord {
            round: next_round,
            diff_hash: diff.hash.clone(),
            file_count: files.len(),
            shortcut_count: findings.len(),
            out_of_scope_count,
            verdict: verdict.as_str().to_string(),
        });
        state.save(repo_root)?;
    }

    Ok(GateReport {
        verdict,
        summary,
        diff_hash: diff.hash,
        round: next_round,
        max_rounds: config.max_rounds,
        total_added: diff.total_added,
        total_removed: diff.total_removed,
        files,
        findings,
        adapters,
        check_results,
        degraded,
    })
}

fn collect_findings(
    repo_root: &Path,
    files: &[FileDiff],
    base_ref: &str,
    staged: bool,
    from_diff_file: bool,
    cfg: &crate::config::ShortcutsConfig,
) -> Result<(Vec<Finding>, Vec<DegradedFile>), ShortcutError> {
    let mut ast_findings = Vec::new();
    let mut degraded = Vec::new();
    let mut masks_by_file: std::collections::HashMap<String, (Vec<String>, Vec<String>)> =
        std::collections::HashMap::new();

    let ignore_set = if cfg.enabled {
        build_ignore_set(cfg)?
    } else {
        globset::GlobSet::empty()
    };

    for file in files {
        let lang = detect_language(&file.path);
        if file.status == FileStatus::Deleted || lang == Language::Other {
            continue;
        }
        // The line rules already skip `ignore_paths`. Applied to AST rules for PHP only, so
        // results for the other languages stay unchanged.
        if lang == Language::Php && ignore_set.is_match(&file.path) {
            continue;
        }
        let mut mark_degraded = |reason: String| {
            if cfg.enabled && lang == Language::Php {
                degraded.push(DegradedFile {
                    path: file.path.clone(),
                    reason,
                });
            }
        };
        let after_source = if staged && !from_diff_file {
            read_git_show(repo_root, ":0", &file.path)
                .or_else(|| std::fs::read_to_string(repo_root.join(&file.path)).ok())
        } else {
            std::fs::read_to_string(repo_root.join(&file.path)).ok()
        };
        let Some(after_source) = after_source else {
            mark_degraded("source not readable as UTF-8 text; line rules only".to_string());
            continue;
        };

        // Only spawn `git show` when lines were actually removed (otherwise assertions cannot drop).
        let before_source = if file.status == FileStatus::Added || file.removed_count == 0 {
            None
        } else {
            let old_path = file.old_path.as_deref().unwrap_or(file.path.as_str());
            read_git_show(repo_root, base_ref, old_path)
        };

        let added_lines: BTreeSet<usize> = file.added_lines.iter().map(|a| a.line).collect();
        if let Some(inspection) = ast::inspect_source(
            &file.path,
            &after_source,
            before_source.as_deref(),
            &added_lines,
            cfg,
        ) {
            masks_by_file.insert(
                file.path.clone(),
                (
                    inspection.code_only.lines().map(str::to_string).collect(),
                    inspection.no_strings.lines().map(str::to_string).collect(),
                ),
            );
            ast_findings.extend(inspection.findings);
            if let Some(reason) = inspection.degraded {
                mark_degraded(reason);
            }
        } else {
            mark_degraded(format!(
                "AST unavailable (nesting over {} levels or parser failure); line rules only",
                ast::MAX_PHP_AST_DEPTH
            ));
        }
    }

    let mut findings = scan_shortcuts_with_masks(files, cfg, |file, line_no| {
        let (code_lines, no_str_lines) = masks_by_file.get(&file.path)?;
        let idx = line_no.checked_sub(1)?;
        let c = code_lines.get(idx)?.clone();
        let s = no_str_lines.get(idx)?.clone();
        Some((c, s))
    })?;

    findings.extend(ast_findings);

    let mut seen = HashSet::new();
    findings.retain(|f| seen.insert((f.path.clone(), f.line, f.rule_id.clone())));
    findings.sort_by(|a, b| a.path.cmp(&b.path).then_with(|| a.line.cmp(&b.line)));

    Ok((findings, degraded))
}

fn short_hash(hash: &str) -> &str {
    if hash.len() > 12 { &hash[..12] } else { hash }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dedups_identical_diff_and_enforces_round_cap() -> Result<(), Box<dyn std::error::Error>> {
        let tmp = tempfile::tempdir()?;
        let diff_file = tmp.path().join("pr.diff");
        let diff1 = "\
diff --git a/src/a.ts b/src/a.ts
index 111..222 100644
--- a/src/a.ts
+++ b/src/a.ts
@@ -1,0 +1,1 @@
+export const a = 1;
";
        let diff2 = "\
diff --git a/src/a.ts b/src/a.ts
index 222..333 100644
--- a/src/a.ts
+++ b/src/a.ts
@@ -1,0 +1,1 @@
+export const a = 2;
";
        let diff3 = "\
diff --git a/src/a.ts b/src/a.ts
index 333..444 100644
--- a/src/a.ts
+++ b/src/a.ts
@@ -1,0 +1,1 @@
+export const a = 3;
";
        let config = Config {
            max_rounds: 2,
            ..Config::default()
        };

        std::fs::write(&diff_file, diff1)?;
        let r1 = evaluate(
            tmp.path(),
            &config,
            &EvaluateOptions {
                diff_file: Some(diff_file.clone()),
                ..EvaluateOptions::default()
            },
        )?;
        assert_eq!(r1.verdict, Verdict::Proceed);
        assert_eq!(r1.round, 1);

        // Same diff again -> Skip (no round consumed)
        let r1_dup = evaluate(
            tmp.path(),
            &config,
            &EvaluateOptions {
                diff_file: Some(diff_file.clone()),
                ..EvaluateOptions::default()
            },
        )?;
        assert_eq!(r1_dup.verdict, Verdict::Skip);
        assert_eq!(r1_dup.round, 1);

        // Round 2 -> Proceed
        std::fs::write(&diff_file, diff2)?;
        let r2 = evaluate(
            tmp.path(),
            &config,
            &EvaluateOptions {
                diff_file: Some(diff_file.clone()),
                ..EvaluateOptions::default()
            },
        )?;
        assert_eq!(r2.verdict, Verdict::Proceed);
        assert_eq!(r2.round, 2);

        // Round 3 -> HumanHandoff (exceeds max_rounds=2)
        std::fs::write(&diff_file, diff3)?;
        let r3 = evaluate(
            tmp.path(),
            &config,
            &EvaluateOptions {
                diff_file: Some(diff_file),
                ..EvaluateOptions::default()
            },
        )?;
        assert_eq!(r3.verdict, Verdict::HumanHandoff);
        assert_eq!(r3.round, 3);
        Ok(())
    }

    #[test]
    fn php_ast_rules_honor_ignore_paths() -> Result<(), Box<dyn std::error::Error>> {
        let tmp = tempfile::tempdir()?;
        let mut diff = String::new();
        for dir in ["api", "legacy"] {
            std::fs::create_dir(tmp.path().join(dir))?;
            // `@` is an AST-only rule; the second file also has a syntax error (degraded).
            for (name, source) in [
                ("a.php", "<?php\n@unlink($f);\n"),
                ("b.php", "<?php\nfunction b( {\n"),
            ] {
                std::fs::write(tmp.path().join(dir).join(name), source)?;
                let added: String = source.lines().map(|l| format!("+{l}\n")).collect();
                diff.push_str(&format!(
                    "diff --git a/{dir}/{name} b/{dir}/{name}\nnew file mode 100644\n--- /dev/null\n+++ b/{dir}/{name}\n@@ -0,0 +1,2 @@\n{added}"
                ));
            }
        }
        let diff_file = tmp.path().join("pr.diff");
        std::fs::write(&diff_file, diff)?;
        let mut config = Config::default();
        config.shortcuts.ignore_paths = vec!["legacy/**".to_string()];

        let report = evaluate(
            tmp.path(),
            &config,
            &EvaluateOptions {
                diff_file: Some(diff_file),
                ..EvaluateOptions::default()
            },
        )?;
        let found: Vec<&str> = report.findings.iter().map(|f| f.path.as_str()).collect();
        let degraded: Vec<&str> = report.degraded.iter().map(|d| d.path.as_str()).collect();
        assert_eq!(found, ["api/a.php"]);
        assert_eq!(degraded, ["api/b.php"]);
        assert_eq!(report.files.len(), 4);
        Ok(())
    }
}
