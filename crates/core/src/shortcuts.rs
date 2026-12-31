use crate::config::ShortcutsConfig;
use crate::diff::FileDiff;
use globset::{Glob, GlobSet, GlobSetBuilder};
use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ShortcutError {
    #[error("invalid ignore_paths glob '{pattern}': {source}")]
    InvalidGlob {
        pattern: String,
        source: globset::Error,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Warning,
    Error,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Finding {
    pub rule_id: String,
    pub severity: Severity,
    pub path: String,
    pub line: usize,
    pub snippet: String,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Language {
    Swift,
    Kotlin,
    TypeScript,
    Python,
    Rust,
    Php,
    Other,
}

pub fn detect_language(path: &str) -> Language {
    let lower = path.to_ascii_lowercase();
    if lower.ends_with(".swift") {
        Language::Swift
    } else if lower.ends_with(".kt") || lower.ends_with(".kts") {
        Language::Kotlin
    } else if lower.ends_with(".ts")
        || lower.ends_with(".tsx")
        || lower.ends_with(".js")
        || lower.ends_with(".jsx")
        || lower.ends_with(".mjs")
        || lower.ends_with(".cjs")
    {
        Language::TypeScript
    } else if lower.ends_with(".py") {
        Language::Python
    } else if lower.ends_with(".rs") {
        Language::Rust
    } else if lower.ends_with(".php") {
        Language::Php
    } else {
        Language::Other
    }
}

pub fn is_allowed_with_reason(
    lang: Language,
    rule_id: &str,
    current: &str,
    prev: Option<&str>,
) -> bool {
    let check_line = |line: &str| {
        let Some(idx) = line.find("reviewgate:allow ") else {
            return false;
        };
        let rest = line[idx + "reviewgate:allow ".len()..].trim();
        let Some((allowed_rule, reason_part)) = rest.split_once("--") else {
            return false;
        };
        allowed_rule.trim() == rule_id && !reason_part.trim().is_empty()
    };

    if check_line(current) {
        return true;
    }

    // Only let a preceding line suppress the next line when it is a standalone comment.
    prev.is_some_and(|p| is_comment(lang, p.trim()) && check_line(p))
}

pub fn scan_shortcuts(
    files: &[FileDiff],
    cfg: &ShortcutsConfig,
) -> Result<Vec<Finding>, ShortcutError> {
    scan_shortcuts_with_masks(files, cfg, |_, _| None)
}

pub(crate) fn build_ignore_set(cfg: &ShortcutsConfig) -> Result<GlobSet, ShortcutError> {
    let mut builder = GlobSetBuilder::new();
    for pattern in &cfg.ignore_paths {
        let glob = Glob::new(pattern).map_err(|source| ShortcutError::InvalidGlob {
            pattern: pattern.clone(),
            source,
        })?;
        builder.add(glob);
    }
    builder
        .build()
        .map_err(|source| ShortcutError::InvalidGlob {
            pattern: "<combined>".to_string(),
            source,
        })
}

pub fn scan_shortcuts_with_masks<'a, F>(
    files: &'a [FileDiff],
    cfg: &ShortcutsConfig,
    mut get_masks: F,
) -> Result<Vec<Finding>, ShortcutError>
where
    F: FnMut(&'a FileDiff, usize) -> Option<(String, String)>,
{
    if !cfg.enabled {
        return Ok(Vec::new());
    }

    let ignore_set = build_ignore_set(cfg)?;

    let mut findings = Vec::new();

    for file in files {
        if ignore_set.is_match(&file.path) {
            continue;
        }
        let lang = detect_language(&file.path);
        if lang == Language::Other {
            continue;
        }

        let is_ignored = |rule: &str| cfg.ignore_rules.iter().any(|r| r == rule);

        for (idx, added) in file.added_lines.iter().enumerate() {
            let raw_line = added.content.as_str();
            let prev_raw = idx
                .checked_sub(1)
                .and_then(|i| file.added_lines.get(i))
                .map(|a| a.content.as_str());

            let masks = get_masks(file, added.line);
            let code_line = masks.as_ref().map(|(c, _)| c.as_str()).unwrap_or(raw_line);
            let no_str_line = masks.as_ref().map(|(_, s)| s.as_str()).unwrap_or(raw_line);
            let code_trimmed = code_line.trim();
            let no_str_trimmed = no_str_line.trim();
            let raw_trimmed = raw_line.trim();

            let mut push = |rule_id: &str, severity: Severity, message: &str| {
                if is_ignored(rule_id) || is_allowed_with_reason(lang, rule_id, raw_line, prev_raw)
                {
                    return;
                }
                findings.push(Finding {
                    rule_id: rule_id.to_string(),
                    severity,
                    path: file.path.clone(),
                    line: added.line,
                    snippet: raw_trimmed.chars().take(120).collect(),
                    message: message.to_string(),
                });
            };

            // 1. Skipped / disabled tests (scan code_only so string literals do not false-positive)
            if is_skipped_test(lang, code_trimmed) {
                push(
                    "test/skipped",
                    Severity::Error,
                    "Skipped or ignored test added in diff",
                );
            }

            // 2. Linter / compiler suppressions (scan no_strings so comment directives stay visible)
            if is_lint_suppression(lang, no_str_trimmed) {
                push(
                    "lint/suppression",
                    Severity::Warning,
                    "Lint or compiler warning suppression added",
                );
            }

            // 3. Type escape hatches (code_only)
            if is_type_escape(lang, code_trimmed) {
                push(
                    "type/escape-hatch",
                    Severity::Warning,
                    "Unsafe type cast or escape hatch added",
                );
            }

            // 4. Swallowed errors (single-line fallback only when AST inspection is unavailable)
            if masks.is_none() && is_swallowed_error(lang, code_trimmed, prev_raw) {
                push(
                    "err/swallowed",
                    Severity::Error,
                    "Error appears swallowed or ignored silently",
                );
            }

            // 5. Unimplemented stubs (code_only; TS `new Error("Not implemented")` handled by AST when on disk)
            let stub_target =
                if masks.is_none() && matches!(lang, Language::TypeScript | Language::Php) {
                    raw_trimmed
                } else {
                    code_trimmed
                };
            if is_stub_added(lang, stub_target) {
                push(
                    "stub/unimplemented",
                    Severity::Warning,
                    "Unimplemented stub or fatalError placeholder added",
                );
            }

            // 6. PHP debug output (fallback only; `php.rs` covers it when the AST is available)
            if masks.is_none() && is_php_debug_output(lang, code_trimmed) {
                push(
                    "debug/leftover",
                    Severity::Warning,
                    "Debug output (var_dump/print_r) added",
                );
            }
        }
    }

    Ok(findings)
}

fn is_skipped_test(lang: Language, t: &str) -> bool {
    match lang {
        Language::Swift => t.contains("XCTSkip(") || t.contains(".disabled("),
        Language::Kotlin => t.contains("@Ignore") || t.contains("@Disabled"),
        Language::TypeScript => {
            t.contains("it.skip(")
                || t.contains("test.skip(")
                || t.contains("describe.skip(")
                || t.starts_with("xit(")
                || t.starts_with("xtest(")
                || t.starts_with("xdescribe(")
        }
        Language::Python => {
            t.contains("@pytest.mark.skip")
                || t.contains("@unittest.skip")
                || t.contains("pytest.skip(")
        }
        Language::Rust => t.contains("#[ignore"),
        // `@group` / `#[Group]` exclusions need the AST; see `php.rs`.
        Language::Php => t.contains("markTestSkipped(") || t.contains("markTestIncomplete("),
        Language::Other => false,
    }
}

fn is_lint_suppression(lang: Language, t: &str) -> bool {
    match lang {
        Language::Swift => t.contains("swiftlint:disable"),
        Language::Kotlin => t.contains("@Suppress(") || t.contains("@file:Suppress("),
        Language::TypeScript => {
            t.contains("@ts-ignore")
                || t.contains("@ts-nocheck")
                || t.contains("eslint-disable")
                || t.contains("biome-ignore")
        }
        Language::Python => t.contains("# noqa") || t.contains("# type: ignore"),
        Language::Rust => t.contains("#[allow(") || t.contains("#![allow("),
        // The `@` operator needs the AST; see `php.rs`.
        Language::Php => {
            t.contains("phpcs:ignore")
                || t.contains("phpcs:disable")
                || t.contains("phpstan-ignore")
                || t.contains("@psalm-suppress")
        }
        Language::Other => false,
    }
}

fn is_type_escape(lang: Language, t: &str) -> bool {
    if is_comment(lang, t) {
        return false;
    }
    match lang {
        Language::Swift => t.contains(" as! ") || t.contains("try! "),
        Language::Kotlin => t.contains("!!"),
        Language::TypeScript => t.contains(" as any") || t.contains(": any"),
        Language::Python | Language::Rust | Language::Php | Language::Other => false,
    }
}

fn is_swallowed_error(lang: Language, t: &str, prev: Option<&str>) -> bool {
    if is_comment(lang, t) {
        return false;
    }
    match lang {
        Language::TypeScript | Language::Kotlin | Language::Swift => {
            let compact: String = t.chars().filter(|c| !c.is_whitespace()).collect();
            compact.contains("catch{}")
                || compact.contains("catch(e){}")
                || compact.contains("catch(_){}")
                || compact.contains("catch(err){}")
                || (compact.contains("catch(_:Exception){}")
                    || compact.contains("catch(e:Exception){}"))
        }
        Language::Python => {
            if t == "pass" {
                if let Some(p) = prev {
                    let pt = p.trim();
                    return pt.starts_with("except") && pt.ends_with(':');
                }
            }
            false
        }
        Language::Rust => false,
        Language::Php => {
            let compact: String = t.chars().filter(|c| !c.is_whitespace()).collect();
            compact
                .split_once("catch(")
                .is_some_and(|(_, rest)| rest.contains("){}"))
        }
        Language::Other => false,
    }
}

fn is_stub_added(lang: Language, t: &str) -> bool {
    if is_comment(lang, t) {
        return false;
    }
    match lang {
        Language::Swift => t.contains("fatalError("),
        Language::Kotlin => t.contains("TODO("),
        Language::TypeScript => {
            t.contains("throw new Error(\"Not implemented")
                || t.contains("throw new Error('Not implemented")
        }
        Language::Python => t.contains("raise NotImplementedError"),
        Language::Rust => t.contains("todo!(") || t.contains("unimplemented!("),
        // Only matches in the no-AST fallback, where strings are not blanked.
        Language::Php => {
            let lower = t.to_ascii_lowercase();
            lower.contains("throw new") && lower.contains("not implemented")
        }
        Language::Other => false,
    }
}

fn is_php_debug_output(lang: Language, t: &str) -> bool {
    lang == Language::Php
        && !is_comment(lang, t)
        && (t.contains("var_dump(") || (t.contains("print_r(") && !t.contains("true)")))
}

fn is_comment(lang: Language, t: &str) -> bool {
    match lang {
        Language::Python => t.starts_with('#'),
        Language::Swift | Language::Kotlin | Language::TypeScript | Language::Rust => {
            t.starts_with("//") || t.starts_with("/*") || t.starts_with('*')
        }
        // `#[` opens a PHP 8 attribute, not a comment.
        Language::Php => {
            t.starts_with("//")
                || t.starts_with("/*")
                || t.starts_with('*')
                || (t.starts_with('#') && !t.starts_with("#["))
        }
        Language::Other => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diff::{AddedLine, FileStatus};

    fn make_diff(path: &str, lines: &[&str]) -> FileDiff {
        FileDiff {
            path: path.to_string(),
            old_path: None,
            status: FileStatus::Modified,
            added_count: lines.len(),
            removed_count: 0,
            added_lines: lines
                .iter()
                .enumerate()
                .map(|(i, c)| AddedLine {
                    line: i + 1,
                    content: (*c).to_string(),
                })
                .collect(),
        }
    }

    #[test]
    fn detects_shortcuts_across_all_target_languages() -> Result<(), ShortcutError> {
        let diffs = vec![
            make_diff(
                "ios/App/Auth.swift",
                &[
                    "let token = raw as! String",
                    "XCTSkip(\"flaky\")",
                    "fatalError(\"todo\")",
                ],
            ),
            make_diff(
                "android/app/Login.kt",
                &[
                    "@Ignore",
                    "@Suppress(\"UNCHECKED_CAST\")",
                    "val name = user!!.name",
                    "TODO(\"finish\")",
                ],
            ),
            make_diff(
                "web/src/pay.ts",
                &[
                    "// @ts-ignore",
                    "const x = payload as any;",
                    "try { run(); } catch (e) {}",
                    "it.skip('works', () => {})",
                ],
            ),
            make_diff(
                "api/service.py",
                &[
                    "@pytest.mark.skip",
                    "except Exception:",
                    "    pass",
                    "raise NotImplementedError",
                ],
            ),
            make_diff(
                "crates/core/src/lib.rs",
                &["#[ignore]", "#[allow(dead_code)]", "todo!()"],
            ),
        ];

        let findings = scan_shortcuts(&diffs, &ShortcutsConfig::default())?;
        assert!(
            findings
                .iter()
                .any(|f| f.path.ends_with("Auth.swift") && f.rule_id == "type/escape-hatch")
        );
        assert!(
            findings
                .iter()
                .any(|f| f.path.ends_with("Auth.swift") && f.rule_id == "test/skipped")
        );
        assert!(
            findings
                .iter()
                .any(|f| f.path.ends_with("Auth.swift") && f.rule_id == "stub/unimplemented")
        );
        assert!(
            findings
                .iter()
                .any(|f| f.path.ends_with("Login.kt") && f.rule_id == "lint/suppression")
        );
        assert!(
            findings
                .iter()
                .any(|f| f.path.ends_with("pay.ts") && f.rule_id == "err/swallowed")
        );
        assert!(
            findings
                .iter()
                .any(|f| f.path.ends_with("service.py") && f.rule_id == "err/swallowed")
        );
        assert!(
            findings
                .iter()
                .any(|f| f.path.ends_with("lib.rs") && f.rule_id == "stub/unimplemented")
        );
        assert_eq!(findings.len(), 17);
        Ok(())
    }

    #[test]
    fn honors_inline_allow_only_when_reason_is_present() -> Result<(), ShortcutError> {
        let diffs = vec![make_diff(
            "web/src/a.ts",
            &[
                "const a = x as any; // reviewgate:allow type/escape-hatch -- external SDK type gap",
                "const b = y as any; // reviewgate:allow type/escape-hatch -- ",
                "// reviewgate:allow type/escape-hatch -- legacy bridge",
                "const c = z as any;",
                "const d = w as any;",
            ],
        )];

        let findings = scan_shortcuts(&diffs, &ShortcutsConfig::default())?;
        assert_eq!(findings.len(), 2);
        assert_eq!(findings[0].line, 2);
        assert_eq!(findings[1].line, 5);
        Ok(())
    }

    #[test]
    fn detects_php_files_and_distinguishes_comments_from_attributes() {
        assert_eq!(detect_language("api/order.php"), Language::Php);
        assert_eq!(detect_language("API/ORDER.PHP"), Language::Php);
        assert_eq!(detect_language("api/order.phpt"), Language::Other);
        assert!(is_comment(Language::Php, "# note"));
        assert!(is_comment(Language::Php, "// note"));
        assert!(!is_comment(Language::Php, "#[Group('slow')]"));
    }

    #[test]
    fn php_line_rules_trigger_without_an_ast() -> Result<(), ShortcutError> {
        let positive = [
            ("$this->markTestSkipped('flaky');", "test/skipped"),
            ("$x = 1; // phpcs:ignore", "lint/suppression"),
            ("// @phpstan-ignore-next-line", "lint/suppression"),
            ("/** @psalm-suppress MixedAssignment */", "lint/suppression"),
            ("try { a(); } catch (\\Throwable $e) {}", "err/swallowed"),
            (
                "throw new Exception('Not implemented');",
                "stub/unimplemented",
            ),
            ("var_dump($order);", "debug/leftover"),
        ];
        for (line, rule) in positive {
            let found = scan_shortcuts(
                &[make_diff("api/a.php", &[line])],
                &ShortcutsConfig::default(),
            )?;
            assert_eq!(found.len(), 1, "{line}");
            assert_eq!(found[0].rule_id, rule, "{line}");
        }

        let negative = [
            "$this->assertSame(1, $x);",
            "// ordinary comment",
            "try { a(); } catch (Throwable $e) { error_log($e); }",
            "throw new Exception('Invalid order');",
            "$s = print_r($order, true);",
        ];
        let found = scan_shortcuts(
            &[make_diff("api/a.php", &negative)],
            &ShortcutsConfig::default(),
        )?;
        assert!(found.is_empty(), "{found:?}");
        Ok(())
    }
}
