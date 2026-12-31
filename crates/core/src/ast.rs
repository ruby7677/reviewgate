use crate::config::ShortcutsConfig;
use crate::php;
use crate::shortcuts::{Finding, Language, Severity, detect_language, is_allowed_with_reason};
use std::collections::{BTreeMap, BTreeSet};
use tree_sitter::{Node, Parser};

/// Output of a single-pass `tree-sitter` inspection of a source file.
pub struct AstInspection {
    /// Source with both string literals and comments blanked with spaces (lines preserved).
    pub code_only: String,
    /// Source with only string literals blanked with spaces (comments preserved).
    pub no_strings: String,
    /// AST-derived findings (multi-line empty catches, TS stub throws, assertion drops).
    pub findings: Vec<Finding>,
    /// Why AST results may be incomplete (PHP only); `None` when inspection was complete.
    pub degraded: Option<String>,
}

/// AST walks are recursive, so deeper PHP trees fall back to line rules instead of
/// risking a stack overflow (which aborts the process and cannot be caught).
pub const MAX_PHP_AST_DEPTH: usize = 1000;

fn grammar_for(lang: Language, path: &str) -> Option<tree_sitter::Language> {
    match lang {
        Language::Swift => Some(tree_sitter_swift::LANGUAGE.into()),
        Language::Kotlin => Some(tree_sitter_kotlin_ng::LANGUAGE.into()),
        Language::TypeScript => {
            let lower = path.to_ascii_lowercase();
            if lower.ends_with(".tsx") || lower.ends_with(".jsx") {
                Some(tree_sitter_typescript::LANGUAGE_TSX.into())
            } else {
                Some(tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into())
            }
        }
        Language::Python => Some(tree_sitter_python::LANGUAGE.into()),
        Language::Rust => Some(tree_sitter_rust::LANGUAGE.into()),
        // LANGUAGE_PHP (not LANGUAGE_PHP_ONLY) also parses HTML mixed with `<?php` blocks.
        Language::Php => Some(tree_sitter_php::LANGUAGE_PHP.into()),
        Language::Other => None,
    }
}

fn parse(lang: Language, path: &str, source: &str) -> Option<tree_sitter::Tree> {
    let grammar = grammar_for(lang, path)?;
    let mut parser = Parser::new();
    parser.set_language(&grammar).ok()?;
    let tree = parser.parse(source, None)?;
    if lang == Language::Php && exceeds_depth(&tree, MAX_PHP_AST_DEPTH) {
        return None;
    }
    Some(tree)
}

/// Iterative depth check, safe on arbitrarily deep trees.
fn exceeds_depth(tree: &tree_sitter::Tree, limit: usize) -> bool {
    let mut cursor = tree.walk();
    let mut depth = 0usize;
    loop {
        if cursor.goto_first_child() {
            depth += 1;
            if depth > limit {
                return true;
            }
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                return false;
            }
            depth -= 1;
        }
    }
}

/// Inspect a file's AST in a single parse pass, returning masked text views and AST findings.
pub fn inspect_source(
    path: &str,
    after_source: &str,
    before_source: Option<&str>,
    added_lines: &BTreeSet<usize>,
    cfg: &ShortcutsConfig,
) -> Option<AstInspection> {
    let lang = detect_language(path);
    if lang == Language::Other {
        return None;
    }

    let after_tree = parse(lang, path, after_source)?;

    let mut code_only = after_source.as_bytes().to_vec();
    let mut no_strings = after_source.as_bytes().to_vec();
    mask_node(
        after_tree.root_node(),
        lang,
        &mut code_only,
        &mut no_strings,
    );
    let code_only_str = String::from_utf8(code_only).ok()?;
    let no_strings_str = String::from_utf8(no_strings).ok()?;

    let wants_before = cfg.enabled
        && !cfg
            .ignore_rules
            .iter()
            .any(|r| r == "test/assertion-removed");
    let before_source = before_source.filter(|_| wants_before);
    let before_tree = before_source.and_then(|src| parse(lang, path, src));

    let degraded = if lang != Language::Php {
        None
    } else if after_tree.root_node().has_error() {
        Some("syntax error in file; AST findings may be incomplete".to_string())
    } else if before_source.is_some()
        && before_tree
            .as_ref()
            .is_none_or(|t| t.root_node().has_error())
    {
        Some(
            "base revision did not parse cleanly; assertion comparison may be incomplete"
                .to_string(),
        )
    } else {
        None
    };

    let mut findings = Vec::new();
    if cfg.enabled {
        collect_ast_findings(
            lang,
            path,
            after_tree.root_node(),
            after_source,
            before_source.zip(before_tree.as_ref()),
            added_lines,
            cfg,
            &mut findings,
        );
        if lang == Language::Php {
            collect_php_findings(
                path,
                after_tree.root_node(),
                after_source,
                &code_only_str,
                added_lines,
                cfg,
                &mut findings,
            );
        }
    }

    Some(AstInspection {
        code_only: code_only_str,
        no_strings: no_strings_str,
        findings,
        degraded,
    })
}

/// Convenience helper for analyzing AST findings directly without masked text copies.
#[cfg(test)]
pub fn analyze_source(
    path: &str,
    after_source: &str,
    before_source: Option<&str>,
    added_lines: &BTreeSet<usize>,
    cfg: &ShortcutsConfig,
) -> Vec<Finding> {
    inspect_source(path, after_source, before_source, added_lines, cfg)
        .map(|res| res.findings)
        .unwrap_or_default()
}

fn collect_php_findings(
    path: &str,
    root: Node<'_>,
    source: &str,
    code_only: &str,
    added_lines: &BTreeSet<usize>,
    cfg: &ShortcutsConfig,
    findings: &mut Vec<Finding>,
) {
    let source_lines: Vec<&str> = source.lines().collect();
    for hit in php::collect_hits(root, path, source.as_bytes(), code_only) {
        let idx = hit.line.saturating_sub(1);
        let current_line = source_lines.get(idx).copied().unwrap_or("");
        let prev_line = idx
            .checked_sub(1)
            .and_then(|i| source_lines.get(i).copied());
        if cfg.ignore_rules.iter().any(|r| r == hit.rule_id)
            || !(added_lines.is_empty() || added_lines.contains(&hit.line))
            || is_allowed_with_reason(Language::Php, hit.rule_id, current_line, prev_line)
        {
            continue;
        }
        findings.push(Finding {
            rule_id: hit.rule_id.to_string(),
            severity: hit.severity,
            path: path.to_string(),
            line: hit.line,
            snippet: current_line.trim().chars().take(120).collect(),
            message: hit.message.to_string(),
        });
    }
}

#[allow(clippy::too_many_arguments)]
fn collect_ast_findings(
    lang: Language,
    path: &str,
    after_root: Node<'_>,
    after_source: &str,
    before: Option<(&str, &tree_sitter::Tree)>,
    added_lines: &BTreeSet<usize>,
    cfg: &ShortcutsConfig,
    findings: &mut Vec<Finding>,
) {
    let is_ignored = |rule: &str| cfg.ignore_rules.iter().any(|r| r == rule);
    let source_lines: Vec<&str> = after_source.lines().collect();

    // 1. Multi-line empty or comment-only catch/except blocks intersecting added lines
    if !is_ignored("err/swallowed") {
        let mut catch_nodes = Vec::new();
        collect_empty_catches(after_root, lang, after_source.as_bytes(), &mut catch_nodes);
        if lang == Language::Php {
            let in_test = php::is_test_path(path);
            catch_nodes.retain(|n| php::is_swallowing_catch(*n, after_source.as_bytes(), in_test));
        }

        for node in catch_nodes {
            let start_line = node.start_position().row + 1;
            let end_line = node.end_position().row + 1;
            let touches_diff = added_lines.is_empty()
                || added_lines
                    .iter()
                    .any(|&l| l >= start_line && l <= end_line);
            if !touches_diff {
                continue;
            }
            let current_line = source_lines
                .get(start_line.saturating_sub(1))
                .copied()
                .unwrap_or("");
            let prev_line = start_line
                .checked_sub(2)
                .and_then(|idx| source_lines.get(idx).copied());
            if is_allowed_with_reason(lang, "err/swallowed", current_line, prev_line) {
                continue;
            }
            let snippet = current_line.trim().chars().take(120).collect();
            findings.push(Finding {
                rule_id: "err/swallowed".to_string(),
                severity: Severity::Error,
                path: path.to_string(),
                line: start_line,
                snippet,
                message: if lang == Language::Php {
                    "Catch block is empty or only returns false/null without logging"
                } else {
                    "Empty or comment-only catch/except block swallows errors"
                }
                .to_string(),
            });
        }
    }

    // 2. TS/JS `throw new Error("Not implemented...")` stub detection on real AST nodes
    if lang == Language::TypeScript && !is_ignored("stub/unimplemented") {
        let mut stubs = Vec::new();
        collect_ts_not_implemented_throws(after_root, after_source.as_bytes(), &mut stubs);
        for node in stubs {
            let start_line = node.start_position().row + 1;
            let end_line = node.end_position().row + 1;
            let touches_diff = added_lines.is_empty()
                || added_lines
                    .iter()
                    .any(|&l| l >= start_line && l <= end_line);
            if !touches_diff {
                continue;
            }
            let current_line = source_lines
                .get(start_line.saturating_sub(1))
                .copied()
                .unwrap_or("");
            let prev_line = start_line
                .checked_sub(2)
                .and_then(|idx| source_lines.get(idx).copied());
            if is_allowed_with_reason(lang, "stub/unimplemented", current_line, prev_line) {
                continue;
            }
            findings.push(Finding {
                rule_id: "stub/unimplemented".to_string(),
                severity: Severity::Warning,
                path: path.to_string(),
                line: start_line,
                snippet: current_line.trim().chars().take(120).collect(),
                message: "Unimplemented stub error thrown in diff".to_string(),
            });
        }
    }

    // 3. Before vs. After assertion count regression (per-function first, file-level fallback)
    if !is_ignored("test/assertion-removed")
        && (lang != Language::Php || php::is_test_path(path))
        && let Some((before_src, before_tree)) = before
    {
        let before_stats =
            collect_assertion_stats(before_tree.root_node(), lang, before_src.as_bytes());
        let after_stats = collect_assertion_stats(after_root, lang, after_source.as_bytes());

        let mut reported_per_fn = false;
        for (name, &(before_count, _)) in &before_stats.by_fn {
            if before_count == 0 {
                continue;
            }
            if let Some(&(after_count, fn_line)) = after_stats.by_fn.get(name)
                && after_count < before_count
            {
                let current_line = source_lines
                    .get(fn_line.saturating_sub(1))
                    .copied()
                    .unwrap_or("");
                let prev_line = fn_line
                    .checked_sub(2)
                    .and_then(|idx| source_lines.get(idx).copied());
                if !is_allowed_with_reason(lang, "test/assertion-removed", current_line, prev_line)
                {
                    reported_per_fn = true;
                    findings.push(Finding {
                        rule_id: "test/assertion-removed".to_string(),
                        severity: Severity::Error,
                        path: path.to_string(),
                        line: fn_line,
                        snippet: format!("{name}: assertions {before_count} -> {after_count}"),
                        message: format!(
                            "Assertion count dropped from {before_count} to {after_count} in '{name}'"
                        ),
                    });
                } else {
                    reported_per_fn = true;
                }
            }
        }

        if !reported_per_fn && before_stats.total > 0 && after_stats.total < before_stats.total {
            let anchor_line = added_lines.iter().next().copied().unwrap_or(1);
            let current_line = source_lines
                .get(anchor_line.saturating_sub(1))
                .copied()
                .unwrap_or("");
            let prev_line = anchor_line
                .checked_sub(2)
                .and_then(|idx| source_lines.get(idx).copied());
            if !is_allowed_with_reason(lang, "test/assertion-removed", current_line, prev_line) {
                findings.push(Finding {
                    rule_id: "test/assertion-removed".to_string(),
                    severity: Severity::Error,
                    path: path.to_string(),
                    line: anchor_line,
                    snippet: format!(
                        "assertions: {} -> {}",
                        before_stats.total, after_stats.total
                    ),
                    message: format!(
                        "Assertion count dropped from {} to {} in modified file",
                        before_stats.total, after_stats.total
                    ),
                });
            }
        }
    }
}

/// PHP kinds blanked like strings; `text` is inline HTML outside `<?php ... ?>`.
fn is_php_string_kind(kind: &str) -> bool {
    matches!(kind, "encapsed_string" | "heredoc" | "nowdoc" | "text")
}

fn is_string_kind(kind: &str) -> bool {
    matches!(
        kind,
        "string"
            | "string_literal"
            | "raw_string_literal"
            | "char_literal"
            | "line_string_literal"
            | "multiline_string_literal"
            | "template_string"
    )
}

fn blank_range(buf: &mut [u8], start: usize, end: usize) {
    let end = end.min(buf.len());
    for byte in &mut buf[start.min(end)..end] {
        if *byte != b'\n' {
            *byte = b' ';
        }
    }
}

fn mask_node(node: Node<'_>, lang: Language, code_only: &mut [u8], no_strings: &mut [u8]) {
    let kind = node.kind();
    if kind.contains("comment") {
        blank_range(code_only, node.start_byte(), node.end_byte());
        return;
    }
    if is_string_kind(kind) || (lang == Language::Php && is_php_string_kind(kind)) {
        blank_range(code_only, node.start_byte(), node.end_byte());
        blank_range(no_strings, node.start_byte(), node.end_byte());
        return;
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        mask_node(child, lang, code_only, no_strings);
    }
}

fn collect_ts_not_implemented_throws<'a>(node: Node<'a>, src: &[u8], out: &mut Vec<Node<'a>>) {
    if node.kind() == "throw_statement" {
        let text = node.utf8_text(src).unwrap_or("").to_ascii_lowercase();
        if text.contains("new error(") && text.contains("not implemented") {
            out.push(node);
            return;
        }
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_ts_not_implemented_throws(child, src, out);
    }
}

fn collect_empty_catches<'a>(node: Node<'a>, lang: Language, src: &[u8], out: &mut Vec<Node<'a>>) {
    let kind = node.kind();
    match lang {
        Language::TypeScript => {
            if kind == "catch_clause"
                && let Some(body) = find_child_by_kind(node, "statement_block")
                && is_block_empty_or_comments(body)
            {
                out.push(node);
            }
        }
        Language::Kotlin => {
            if kind == "catch_block" {
                let body = find_child_by_kind(node, "statements")
                    .or_else(|| find_child_by_kind(node, "block"));
                match body {
                    Some(b) if is_block_empty_or_comments(b) => out.push(node),
                    None => {
                        // A catch_block with `{}` and no `statements` child
                        out.push(node);
                    }
                    _ => {}
                }
            }
        }
        Language::Swift => {
            if kind == "catch_block" {
                let has_meaningful_stmt = node_has_swift_statement(node);
                if !has_meaningful_stmt {
                    out.push(node);
                }
            }
        }
        Language::Python => {
            if kind == "except_clause"
                && let Some(block) = find_child_by_kind(node, "block")
                && is_python_block_empty_or_pass(block, src)
            {
                out.push(node);
            }
        }
        // Every catch is a candidate; `php::is_swallowing_catch` decides, as it needs the path.
        Language::Php => {
            if kind == "catch_clause" {
                out.push(node);
            }
        }
        Language::Rust | Language::Other => {}
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_empty_catches(child, lang, src, out);
    }
}

fn find_child_by_kind<'a>(node: Node<'a>, target: &str) -> Option<Node<'a>> {
    let mut cursor = node.walk();
    node.children(&mut cursor).find(|c| c.kind() == target)
}

fn is_block_empty_or_comments(block: Node<'_>) -> bool {
    let mut cursor = block.walk();
    for child in block.named_children(&mut cursor) {
        let k = child.kind();
        if !k.contains("comment") {
            return false;
        }
    }
    true
}

fn node_has_swift_statement(catch_node: Node<'_>) -> bool {
    let mut cursor = catch_node.walk();
    for child in catch_node.named_children(&mut cursor) {
        let k = child.kind();
        // Ignore catch header metadata and comments; anything else inside `{ ... }` is a statement.
        if k.contains("comment")
            || k == "catch_keyword"
            || k == "pattern"
            || k == "where_clause"
            || k == "binding_pattern_kind"
            || k == "identifier"
            || k == "value_binding_pattern"
            || k == "type_casting_pattern"
            || k == "simple_identifier"
            || k == "user_type"
        {
            continue;
        }
        if k == "statements" {
            return !is_block_empty_or_comments(child);
        }
        return true;
    }
    false
}

fn is_python_block_empty_or_pass(block: Node<'_>, src: &[u8]) -> bool {
    let mut cursor = block.walk();
    for child in block.named_children(&mut cursor) {
        let k = child.kind();
        if k.contains("comment") || k == "pass_statement" {
            continue;
        }
        if k == "expression_statement" {
            let text = child.utf8_text(src).unwrap_or("").trim();
            if text == "..." {
                continue;
            }
        }
        return false;
    }
    true
}

#[derive(Default)]
struct AssertionStats {
    total: usize,
    by_fn: BTreeMap<String, (usize, usize)>,
}

fn collect_assertion_stats(root: Node<'_>, lang: Language, src: &[u8]) -> AssertionStats {
    let mut stats = AssertionStats::default();
    walk_assertions(root, lang, src, None, &mut stats);
    stats
}

fn enclosing_fn_name(node: Node<'_>, lang: Language, src: &[u8]) -> Option<String> {
    let kind = node.kind();
    match lang {
        Language::Rust if kind == "function_item" => node
            .child_by_field_name("name")
            .and_then(|n| n.utf8_text(src).ok())
            .map(str::to_string),
        Language::Php if matches!(kind, "function_definition" | "method_declaration") => node
            .child_by_field_name("name")
            .and_then(|n| n.utf8_text(src).ok())
            .map(str::to_string),
        Language::Python if kind == "function_definition" => node
            .child_by_field_name("name")
            .and_then(|n| n.utf8_text(src).ok())
            .map(str::to_string),
        Language::Swift | Language::Kotlin if kind == "function_declaration" => node
            .child_by_field_name("name")
            .or_else(|| find_child_by_kind(node, "simple_identifier"))
            .or_else(|| find_child_by_kind(node, "identifier"))
            .and_then(|n| n.utf8_text(src).ok())
            .map(str::to_string),
        Language::TypeScript => {
            if kind == "function_declaration" {
                node.child_by_field_name("name")
                    .and_then(|n| n.utf8_text(src).ok())
                    .map(str::to_string)
            } else if kind == "call_expression" {
                let callee = node
                    .child_by_field_name("function")
                    .and_then(|n| n.utf8_text(src).ok())
                    .unwrap_or("");
                if matches!(callee, "test" | "it" | "test.only" | "it.only") {
                    let args = node.child_by_field_name("arguments")?;
                    let first_arg = args.named_child(0)?;
                    let raw = first_arg.utf8_text(src).ok()?.trim();
                    let title = raw.trim_matches(|c| c == '"' || c == '\'' || c == '`');
                    if !title.is_empty() {
                        return Some(title.to_string());
                    }
                }
                None
            } else {
                None
            }
        }
        _ => None,
    }
}

fn is_assertion_node(node: Node<'_>, lang: Language, src: &[u8]) -> bool {
    let kind = node.kind();
    match lang {
        Language::Rust => {
            if kind == "macro_invocation" {
                let name = node
                    .child_by_field_name("macro")
                    .and_then(|n| n.utf8_text(src).ok())
                    .unwrap_or("");
                matches!(
                    name,
                    "assert"
                        | "assert_eq"
                        | "assert_ne"
                        | "debug_assert"
                        | "debug_assert_eq"
                        | "debug_assert_ne"
                )
            } else {
                false
            }
        }
        Language::Python => {
            if kind == "assert_statement" {
                true
            } else if kind == "call" {
                let callee = node
                    .child_by_field_name("function")
                    .and_then(|n| n.utf8_text(src).ok())
                    .unwrap_or("");
                callee.starts_with("self.assert")
                    || callee == "pytest.raises"
                    || callee.ends_with(".assert_called")
                    || callee.contains(".assert_called_")
            } else {
                false
            }
        }
        Language::TypeScript => {
            if kind == "call_expression" {
                let callee = node
                    .child_by_field_name("function")
                    .and_then(|n| n.utf8_text(src).ok())
                    .unwrap_or("");
                callee == "expect"
                    || callee == "assert"
                    || callee.starts_with("assert.")
                    || callee.starts_with("expect.")
            } else {
                false
            }
        }
        Language::Swift => {
            if kind == "call_expression" {
                let callee = node
                    .named_child(0)
                    .and_then(|n| n.utf8_text(src).ok())
                    .unwrap_or("");
                callee.starts_with("XCTAssert")
                    || callee == "XCTFail"
                    || callee == "#expect"
                    || callee == "#require"
            } else {
                false
            }
        }
        Language::Kotlin => {
            if kind == "call_expression" {
                let callee = node
                    .named_child(0)
                    .and_then(|n| n.utf8_text(src).ok())
                    .unwrap_or("");
                let short = callee.rsplit('.').next().unwrap_or(callee);
                matches!(
                    short,
                    "assertEquals"
                        | "assertNotEquals"
                        | "assertTrue"
                        | "assertFalse"
                        | "assertNull"
                        | "assertNotNull"
                        | "assertThrows"
                        | "assertFailsWith"
                        | "assertThat"
                        | "verify"
                )
            } else {
                false
            }
        }
        Language::Php => php::is_assertion(node, src),
        Language::Other => false,
    }
}

fn walk_assertions(
    node: Node<'_>,
    lang: Language,
    src: &[u8],
    current_fn: Option<&str>,
    stats: &mut AssertionStats,
) {
    let entered = enclosing_fn_name(node, lang, src);
    let active_fn = match &entered {
        Some(name) => {
            let line = node.start_position().row + 1;
            stats.by_fn.entry(name.clone()).or_insert((0, line));
            Some(name.as_str())
        }
        None => current_fn,
    };

    if is_assertion_node(node, lang, src) {
        stats.total += 1;
        if let Some(name) = active_fn
            && let Some((count, _)) = stats.by_fn.get_mut(name)
        {
            *count += 1;
        }
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        walk_assertions(child, lang, src, active_fn, stats);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_multiline_empty_and_comment_only_catches() {
        let ts_src = "\
try {
  charge();
} catch (err) {
  // silently ignored
}
";
        let findings = analyze_source(
            "web/pay.ts",
            ts_src,
            None,
            &BTreeSet::from([3]),
            &ShortcutsConfig::default(),
        );
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].rule_id, "err/swallowed");

        let py_src = "\
try:
    save()
except Exception:
    # ignore
    pass
";
        let py_findings = analyze_source(
            "api/save.py",
            py_src,
            None,
            &BTreeSet::from([3, 5]),
            &ShortcutsConfig::default(),
        );
        assert_eq!(py_findings.len(), 1);
        assert_eq!(py_findings[0].rule_id, "err/swallowed");

        let kt_src = "\
fun run() {
    try {
        pay()
    } catch (e: Exception) {
        // swallow
    }
}
";
        let kt_findings = analyze_source(
            "android/Pay.kt",
            kt_src,
            None,
            &BTreeSet::from([4]),
            &ShortcutsConfig::default(),
        );
        assert_eq!(kt_findings.len(), 1);
        assert_eq!(kt_findings[0].rule_id, "err/swallowed");

        let swift_src = "\
func run() {
    do {
        try save()
    } catch {
        // swallow
    }
}
";
        let swift_findings = analyze_source(
            "ios/Save.swift",
            swift_src,
            None,
            &BTreeSet::from([4]),
            &ShortcutsConfig::default(),
        );
        assert_eq!(swift_findings.len(), 1);
        assert_eq!(swift_findings[0].rule_id, "err/swallowed");
    }

    #[test]
    fn ignores_non_empty_catch_blocks() {
        let ts_src = "\
try {
  charge();
} catch (err) {
  reportError(err);
}
";
        let findings = analyze_source(
            "web/pay.ts",
            ts_src,
            None,
            &BTreeSet::from([3]),
            &ShortcutsConfig::default(),
        );
        assert!(findings.is_empty());
    }

    #[test]
    fn detects_per_function_assertion_drop_even_when_file_total_matches() {
        let rs_before = "\
#[test]
fn test_a() {
    assert_eq!(1 + 1, 2);
    assert!(true);
}

#[test]
fn test_b() {
    assert_eq!(2 + 2, 4);
}
";
        let rs_after = "\
#[test]
fn test_a() {
    assert_eq!(1 + 1, 2);
}

#[test]
fn test_b() {
    assert_eq!(2 + 2, 4);
    assert!(2 < 5);
}
";
        let findings = analyze_source(
            "src/math.rs",
            rs_after,
            Some(rs_before),
            &BTreeSet::from([3, 9]),
            &ShortcutsConfig::default(),
        );
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].rule_id, "test/assertion-removed");
        assert!(findings[0].snippet.contains("test_a"));
        assert!(findings[0].snippet.contains("2 -> 1"));
    }

    #[test]
    fn detects_removed_assertions_across_languages() {
        let rs_before = "\
#[test]
fn adds() {
    assert_eq!(1 + 1, 2);
    assert!(true);
}
";
        let rs_after = "\
#[test]
fn adds() {
    assert_eq!(1 + 1, 2);
}
";
        let rs_findings = analyze_source(
            "src/math.rs",
            rs_after,
            Some(rs_before),
            &BTreeSet::from([3]),
            &ShortcutsConfig::default(),
        );
        assert_eq!(rs_findings.len(), 1);
        assert_eq!(rs_findings[0].rule_id, "test/assertion-removed");

        let ts_before = "test('ok', () => { expect(1).toBe(1); expect(2).toBe(2); });";
        let ts_after = "test('ok', () => { expect(1).toBe(1); });";
        let ts_findings = analyze_source(
            "web/math.test.ts",
            ts_after,
            Some(ts_before),
            &BTreeSet::from([1]),
            &ShortcutsConfig::default(),
        );
        assert_eq!(ts_findings.len(), 1);
        assert_eq!(ts_findings[0].rule_id, "test/assertion-removed");
        assert!(ts_findings[0].snippet.contains("ok"));

        let py_before = "def test_ok():\n    assert a == 1\n    assert b == 2\n";
        let py_after = "def test_ok():\n    assert a == 1\n";
        let py_findings = analyze_source(
            "tests/test_ok.py",
            py_after,
            Some(py_before),
            &BTreeSet::from([2]),
            &ShortcutsConfig::default(),
        );
        assert_eq!(py_findings.len(), 1);
        assert_eq!(py_findings[0].rule_id, "test/assertion-removed");
        assert!(py_findings[0].snippet.contains("test_ok"));

        let swift_before = "func testOk() { XCTAssertEqual(1, 1); XCTAssertTrue(true) }";
        let swift_after = "func testOk() { XCTAssertEqual(1, 1) }";
        let swift_findings = analyze_source(
            "ios/Tests/OkTests.swift",
            swift_after,
            Some(swift_before),
            &BTreeSet::from([1]),
            &ShortcutsConfig::default(),
        );
        assert_eq!(swift_findings.len(), 1);
        assert_eq!(swift_findings[0].rule_id, "test/assertion-removed");
        assert!(swift_findings[0].snippet.contains("testOk"));

        let kt_before = "fun testOk() { assertEquals(1, 1); assertTrue(true) }";
        let kt_after = "fun testOk() { assertEquals(1, 1) }";
        let kt_findings = analyze_source(
            "android/OkTest.kt",
            kt_after,
            Some(kt_before),
            &BTreeSet::from([1]),
            &ShortcutsConfig::default(),
        );
        assert_eq!(kt_findings.len(), 1);
        assert_eq!(kt_findings[0].rule_id, "test/assertion-removed");
        assert!(kt_findings[0].snippet.contains("testOk"));
    }

    #[test]
    fn masks_inline_strings_and_comments_without_shifting_lines() {
        let rs_src = "let pat = \"#[ignore]\";\n#[ignore]\n// #[allow(dead_code)]\n";
        let Some(res) = inspect_source(
            "src/lib.rs",
            rs_src,
            None,
            &BTreeSet::new(),
            &ShortcutsConfig::default(),
        ) else {
            panic!("expected Rust source to parse");
        };
        let code_lines: Vec<&str> = res.code_only.lines().collect();
        let no_str_lines: Vec<&str> = res.no_strings.lines().collect();
        assert!(!code_lines[0].contains("#[ignore]"));
        assert!(code_lines[1].contains("#[ignore]"));
        assert!(!code_lines[2].contains("#[allow("));
        assert!(!no_str_lines[0].contains("#[ignore]"));
        assert!(no_str_lines[2].contains("#[allow("));
    }

    fn inspect_php(after: &str, before: Option<&str>) -> Option<AstInspection> {
        inspect_source(
            "api/order.php",
            after,
            before,
            &BTreeSet::new(),
            &ShortcutsConfig::default(),
        )
    }

    fn nested_php(depth: usize) -> String {
        format!("<?php\n$a = {}1{};\n", "(".repeat(depth), ")".repeat(depth))
    }

    #[test]
    fn masks_php_strings_comments_heredoc_and_inline_html() {
        let src = "<b>exit;</b>\n<?php\n$a = 'exit;';\n$b = \"exit; $a\";\n$c = <<<TXT\nexit;\nTXT;\n// exit;\nexit;\n";
        let Some(res) = inspect_php(src, None) else {
            panic!("expected PHP source to parse");
        };
        assert_eq!(res.degraded, None);
        assert_eq!(res.code_only.matches("exit;").count(), 1);
        assert_eq!(res.code_only.lines().nth(8), Some("exit;"));
        assert_eq!(res.no_strings.matches("exit;").count(), 2);
        assert_eq!(res.code_only.lines().count(), src.lines().count());
    }

    #[test]
    fn php_syntax_errors_are_marked_degraded_but_still_inspected() {
        let Some(res) = inspect_php("<?php\nfunction broken( {\n", None) else {
            panic!("expected partial PHP AST");
        };
        assert!(res.degraded.is_some_and(|r| r.contains("syntax error")));
    }

    #[test]
    fn php_depth_limit_fails_open_without_overflowing() {
        assert!(inspect_php(&nested_php(MAX_PHP_AST_DEPTH - 50), None).is_some());
        assert!(inspect_php(&nested_php(100_000), None).is_none());

        let Some(res) = inspect_php("<?php\n$a = 1;\n", Some(&nested_php(100_000))) else {
            panic!("expected current revision to parse");
        };
        assert!(res.degraded.is_some_and(|r| r.contains("base revision")));
    }
}
