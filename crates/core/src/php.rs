//! PHP-specific AST rules. Everything here is only reached for `Language::Php`.

use crate::shortcuts::Severity;
use tree_sitter::Node;

/// `@group` names conventionally excluded from default PHPUnit runs.
const EXCLUDED_GROUPS: &[&str] = &[
    "broken", "disabled", "exclude", "excluded", "flaky", "ignore", "ignored", "skip", "skipped",
    "slow", "wip",
];

pub struct PhpHit {
    pub rule_id: &'static str,
    pub severity: Severity,
    /// 1-based line the finding is anchored to.
    pub line: usize,
    pub message: &'static str,
}

fn text<'a>(node: Node<'_>, src: &'a [u8]) -> &'a str {
    node.utf8_text(src).unwrap_or("").trim()
}

fn line_of(node: Node<'_>) -> usize {
    node.start_position().row + 1
}

/// Statements of a block, or the single statement of a brace-less body. Comments are dropped.
fn statements(body: Node<'_>) -> Vec<Node<'_>> {
    if !matches!(body.kind(), "compound_statement" | "colon_block") {
        return vec![body];
    }
    let mut cursor = body.walk();
    body.named_children(&mut cursor)
        .filter(|c| !c.kind().contains("comment"))
        .collect()
}

/// Split `snake_case` / `camelCase` / `kebab-case` into lowercase words.
fn words(name: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut prev_lower = false;
    let mut start_new = true;
    for c in name.chars() {
        if !c.is_alphanumeric() {
            start_new = true;
            continue;
        }
        if start_new || (c.is_uppercase() && prev_lower) {
            out.push(String::new());
            start_new = false;
        }
        if let Some(word) = out.last_mut() {
            word.extend(c.to_lowercase());
        }
        prev_lower = c.is_lowercase() || c.is_ascii_digit();
    }
    out
}

/// True when a directory or file name contains `test` / `tests` as a whole word.
pub fn is_test_path(path: &str) -> bool {
    words(path).iter().any(|w| w == "test" || w == "tests")
}

fn callee<'a>(node: Node<'_>, src: &'a [u8]) -> Option<&'a str> {
    let field = match node.kind() {
        "function_call_expression" => "function",
        "member_call_expression" | "nullsafe_member_call_expression" | "scoped_call_expression" => {
            "name"
        }
        _ => return None,
    };
    Some(text(node.child_by_field_name(field)?, src).trim_start_matches('\\'))
}

/// A statement that makes a hand-written test fail: `throw`, non-zero `exit`, `fail(...)`,
/// `$fail(...)` or a `$failed++` style counter.
fn is_failure_statement(stmt: Node<'_>, src: &[u8]) -> bool {
    let t = text(stmt, src);
    match stmt.kind() {
        "exit_statement" => !matches!(
            t.replace(char::is_whitespace, "").as_str(),
            "exit" | "exit;" | "exit()" | "exit();" | "exit(0)" | "exit(0);"
        ),
        "expression_statement" => {
            t.starts_with("throw ")
                || t.starts_with("fail(")
                || t.starts_with("$fail")
                || t.starts_with("$this->fail(")
                || t.starts_with("self::fail(")
        }
        _ => false,
    }
}

/// `try { ...; throw new X('should have been rejected'); } catch (...)`: expected-exception test.
fn try_expects_exception(try_node: Node<'_>, src: &[u8]) -> bool {
    try_node.kind() == "try_statement"
        && try_node
            .child_by_field_name("body")
            .and_then(|body| statements(body).last().copied())
            .is_some_and(|last| is_failure_statement(last, src))
}

/// Counted only in test files (the caller gates on [`is_test_path`]).
pub fn is_assertion(node: Node<'_>, src: &[u8]) -> bool {
    match node.kind() {
        "if_statement" | "else_if_clause" => node.child_by_field_name("body").is_some_and(|body| {
            statements(body)
                .iter()
                .any(|s| is_failure_statement(*s, src))
        }),
        "try_statement" => try_expects_exception(node, src),
        _ => callee(node, src).is_some_and(|name| {
            !matches!(name, "password_verify" | "openssl_verify")
                && words(name)
                    .iter()
                    .any(|w| matches!(w.as_str(), "assert" | "check" | "verify" | "expect"))
        }),
    }
}

/// A catch clause that is empty, comment-only, or only returns false/null. In test files the
/// expected-exception idiom is exempt.
pub fn is_swallowing_catch(node: Node<'_>, src: &[u8], in_test: bool) -> bool {
    if node.kind() != "catch_clause" {
        return false;
    }
    let Some(body) = node.child_by_field_name("body") else {
        return false;
    };
    let swallows = match statements(body).as_slice() {
        [] => true,
        [only] if only.kind() == "return_statement" => matches!(
            text(*only, src)
                .trim_start_matches(|c: char| c.is_ascii_alphabetic())
                .trim_end_matches(';')
                .trim()
                .to_ascii_lowercase()
                .as_str(),
            "" | "false" | "null"
        ),
        _ => false,
    };
    swallows
        && !(in_test
            && node
                .parent()
                .is_some_and(|try_node| try_expects_exception(try_node, src)))
}

/// Collect `@` suppression, excluded test groups, stubs, `die`/`exit` and debug output.
/// `code_only` is the source with strings and comments blanked.
pub fn collect_hits(root: Node<'_>, path: &str, src: &[u8], code_only: &str) -> Vec<PhpHit> {
    let in_tools = path.split('/').rev().skip(1).any(|dir| dir == "tools");
    let is_cli_aware = code_only.contains("PHP_SAPI") || code_only.contains("php_sapi_name");
    let in_test = is_test_path(path);
    let ctx = Ctx {
        src,
        in_test,
        report_exits: !in_tools && !is_cli_aware && !in_test,
    };
    let mut hits = Vec::new();
    walk(root, &ctx, ExitScope::TopLevel, &mut hits);
    hits
}

struct Ctx<'a> {
    src: &'a [u8],
    in_test: bool,
    report_exits: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ExitScope {
    TopLevel,
    Function,
    /// Declared `: never`, so terminating is its documented purpose.
    NeverReturns,
}

fn walk(node: Node<'_>, ctx: &Ctx<'_>, scope: ExitScope, hits: &mut Vec<PhpHit>) {
    let mut scope = scope;
    let mut push = |rule_id, severity, line, message| {
        hits.push(PhpHit {
            rule_id,
            severity,
            line,
            message,
        });
    };

    match node.kind() {
        "function_definition" | "method_declaration" | "anonymous_function" | "arrow_function" => {
            scope = match node.child_by_field_name("return_type") {
                Some(t) if text(t, ctx.src).eq_ignore_ascii_case("never") => {
                    ExitScope::NeverReturns
                }
                _ => ExitScope::Function,
            };
            if let Some(line) = stub_throw_line(node, ctx.src) {
                push(
                    "stub/unimplemented",
                    Severity::Warning,
                    line,
                    "Function body only throws a not-implemented exception",
                );
            }
        }
        "error_suppression_expression" if !(ctx.in_test && is_file_cleanup(node, ctx.src)) => push(
            "lint/suppression",
            Severity::Warning,
            line_of(node),
            "PHP @ error suppression operator added",
        ),
        "comment" => {
            for (offset, line) in text(node, ctx.src).lines().enumerate() {
                if comment_excludes_group(line) {
                    push(
                        "test/skipped",
                        Severity::Error,
                        line_of(node) + offset,
                        "Test added to a commonly excluded @group",
                    );
                }
            }
        }
        "attribute" if attribute_excludes_group(text(node, ctx.src)) => push(
            "test/skipped",
            Severity::Error,
            line_of(node),
            "Test added to a commonly excluded #[Group]",
        ),
        "function_call_expression" if is_debug_dump(node, ctx.src) => push(
            "debug/leftover",
            Severity::Warning,
            line_of(node),
            "Debug output (var_dump/print_r) added",
        ),
        _ => {}
    }

    if ctx.report_exits
        && scope != ExitScope::NeverReturns
        && let Some(is_die) = terminator(node, ctx.src)
        && (is_die || scope == ExitScope::Function)
    {
        push(
            "stub/unimplemented",
            Severity::Warning,
            line_of(node),
            "Leftover die/exit outside a CLI entry point",
        );
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        walk(child, ctx, scope, hits);
    }
}

/// `Some(true)` for `die`, `Some(false)` for `exit`. The grammar yields `exit_statement` for
/// `exit;`, but a call or a bare name for `die(...)`, `die;` and `... or exit(1)`.
fn terminator(node: Node<'_>, src: &[u8]) -> Option<bool> {
    let name = match node.kind() {
        "exit_statement" => return Some(false),
        "function_call_expression" => callee(node, src)?,
        "name"
            if node.parent().is_some_and(|p| {
                matches!(p.kind(), "expression_statement" | "binary_expression")
            }) =>
        {
            text(node, src)
        }
        _ => return None,
    };
    match name.to_ascii_lowercase().as_str() {
        "die" => Some(true),
        "exit" => Some(false),
        _ => None,
    }
}

fn stub_throw_line(function: Node<'_>, src: &[u8]) -> Option<usize> {
    let body = function.child_by_field_name("body")?;
    if body.kind() != "compound_statement" {
        return None;
    }
    let stmts = statements(body);
    let [only] = stmts.as_slice() else {
        return None;
    };
    let t = text(*only, src).to_lowercase();
    let is_stub = t.starts_with("throw ")
        && [
            "not implemented",
            "notimplemented",
            "not yet implemented",
            "unimplemented",
            "todo",
            "尚未實作",
            "未實作",
        ]
        .iter()
        .any(|marker| t.contains(marker));
    is_stub.then(|| line_of(*only))
}

/// `@unlink(...)` / `@rmdir(...)`: routine temp-file cleanup, exempt in test files.
fn is_file_cleanup(suppression: Node<'_>, src: &[u8]) -> bool {
    suppression
        .named_child(0)
        .and_then(|operand| callee(operand, src))
        .is_some_and(|name| matches!(name.to_ascii_lowercase().as_str(), "unlink" | "rmdir"))
}

/// `print_r($x, true)` returns a string instead of printing, so it is not debug output.
fn is_debug_dump(node: Node<'_>, src: &[u8]) -> bool {
    match callee(node, src).map(str::to_ascii_lowercase).as_deref() {
        Some("var_dump") => true,
        Some("print_r") => {
            let Some(args) = node.child_by_field_name("arguments") else {
                return true;
            };
            let mut cursor = args.walk();
            let second = args
                .named_children(&mut cursor)
                .filter(|c| c.kind() == "argument")
                .nth(1);
            second.is_none_or(|a| text(a, src).to_ascii_lowercase().ends_with("false"))
        }
        _ => false,
    }
}

fn is_excluded_group(name: &str) -> bool {
    EXCLUDED_GROUPS
        .iter()
        .any(|g| name.trim().eq_ignore_ascii_case(g))
}

fn comment_excludes_group(line: &str) -> bool {
    line.split_once("@group ")
        .and_then(|(_, rest)| rest.split_whitespace().next())
        .is_some_and(is_excluded_group)
}

fn attribute_excludes_group(attribute: &str) -> bool {
    let Some((name, args)) = attribute.split_once('(') else {
        return false;
    };
    name.trim().rsplit('\\').next() == Some("Group")
        && is_excluded_group(args.trim_end_matches(')').trim().trim_matches(['\'', '"']))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::analyze_source;
    use crate::config::ShortcutsConfig;
    use std::collections::BTreeSet;

    /// `(rule_id, line)` of every finding, sorted, treating the whole file as added.
    fn hits(path: &str, body: &str, before: Option<&str>) -> Vec<(String, usize)> {
        let before = before.map(|b| format!("<?php\n{b}"));
        let mut out: Vec<_> = analyze_source(
            path,
            &format!("<?php\n{body}"),
            before.as_deref(),
            &BTreeSet::new(),
            &ShortcutsConfig::default(),
        )
        .into_iter()
        .map(|f| (f.rule_id, f.line))
        .collect();
        out.sort();
        out
    }

    fn at(rule: &str, line: usize) -> Vec<(String, usize)> {
        vec![(rule.to_string(), line)]
    }

    #[test]
    fn recognises_test_paths_by_whole_word() {
        for p in [
            "tests/run.php",
            "tests/fixtures/a.php",
            "src/OrderTest.php",
            "sms-order-retry.test.php",
            "tools/store-data/test.php",
        ] {
            assert!(is_test_path(p), "{p}");
        }
        for p in ["api/latest.php", "api/contest.php", "api/attestation.php"] {
            assert!(!is_test_path(p), "{p}");
        }
    }

    #[test]
    fn excluded_groups_trigger_and_ordinary_groups_do_not() {
        let t = "tests/a-test.php";
        assert_eq!(
            hits(t, "/**\n * @group slow\n */\nfunction a() {}\n", None),
            at("test/skipped", 3)
        );
        assert_eq!(
            hits(t, "#[Group('skip')]\nfunction a() {}\n", None),
            at("test/skipped", 2)
        );
        assert!(hits(t, "/** @group checkout */\nfunction a() {}\n", None).is_empty());
        assert!(hits(t, "#[Group('checkout')]\nfunction a() {}\n", None).is_empty());
    }

    #[test]
    fn at_operator_triggers_but_docblock_tags_and_strings_do_not() {
        let p = "api/a.php";
        assert_eq!(
            hits(p, "$x = @fopen($f, 'r');\n", None),
            at("lint/suppression", 2)
        );
        assert!(hits(p, "/** @param int $a */\n$x = 'a@b.com';\n", None).is_empty());
    }

    #[test]
    fn suppressed_cleanup_is_exempt_only_in_tests() {
        let t = "tests/a-test.php";
        for body in ["@unlink($f);\n", "@rmdir($d);\n", "@\\unlink($f);\n"] {
            assert!(hits(t, body, None).is_empty(), "{body}");
            assert_eq!(
                hits("api/a.php", body, None),
                at("lint/suppression", 2),
                "{body}"
            );
        }
        for body in [
            "@fopen($f, 'r');\n",
            "@$a['k'];\n",
            "@fclose(unlink($f));\n",
        ] {
            assert_eq!(hits(t, body, None), at("lint/suppression", 2), "{body}");
        }
    }

    #[test]
    fn swallowed_catches_trigger_and_handled_ones_do_not() {
        let p = "api/a.php";
        for body in [
            "try { a(); } catch (E) {}\n",
            "try { a(); } catch (E $e) { /* ignore */ }\n",
            "try { a(); } catch (E $e) { return false; }\n",
            "try { a(); } catch (E $e) { return NULL; }\n",
            "try { a(); } catch (E $e) { return; }\n",
        ] {
            assert_eq!(hits(p, body, None), at("err/swallowed", 2), "{body}");
        }
        for body in [
            "try { a(); } catch (E $e) { error_log($e); return false; }\n",
            "try { a(); } catch (E $e) { throw $e; }\n",
            "try { a(); } catch (E $e) { return fallback(); }\n",
        ] {
            assert!(hits(p, body, None).is_empty(), "{body}");
        }
    }

    #[test]
    fn expected_exception_idiom_is_exempt_only_in_tests() {
        let idiom = "try { a(); throw new Exception('accepted'); } catch (E $e) {}\n";
        assert!(hits("tests/a-test.php", idiom, None).is_empty());
        assert_eq!(hits("api/a.php", idiom, None), at("err/swallowed", 2));
        assert_eq!(
            hits("tests/a-test.php", "try { a(); } catch (E $e) {}\n", None),
            at("err/swallowed", 2)
        );
    }

    #[test]
    fn stub_bodies_trigger_and_guard_throws_do_not() {
        let p = "api/a.php";
        for msg in ["Not implemented", "TODO", "尚未實作"] {
            let body = format!("function a() {{\n    throw new Exception('{msg}');\n}}\n");
            assert_eq!(hits(p, &body, None), at("stub/unimplemented", 3), "{msg}");
        }
        assert!(
            hits(
                p,
                "function a() { throw new Exception('Invalid'); }\n",
                None
            )
            .is_empty()
        );
        assert!(
            hits(
                p,
                "function a($x) { if ($x) { throw new E('not implemented'); } return 1; }\n",
                None
            )
            .is_empty()
        );
    }

    #[test]
    fn die_and_exit_follow_entry_point_rules() {
        let p = "api/a.php";
        for body in [
            "die('x');\n",
            "die;\n",
            "$db or die('x');\n",
            "function a() { exit; }\n",
            "function a($x) { $x or exit(1); }\n",
        ] {
            assert_eq!(hits(p, body, None), at("stub/unimplemented", 2), "{body}");
        }
        for body in [
            "exit;\n",
            "if ($a) { exit; }\n",
            "function a(): never { exit; }\n",
            "if (PHP_SAPI !== 'cli') { die('x'); }\n",
        ] {
            assert!(hits(p, body, None).is_empty(), "{body}");
        }
        assert!(hits("tools/a.php", "die('x');\n", None).is_empty());
        assert!(hits("tests/a-test.php", "die('x');\n", None).is_empty());
    }

    #[test]
    fn debug_dumps_trigger_unless_print_r_returns() {
        let p = "api/a.php";
        for body in [
            "var_dump($a);\n",
            "\\var_dump($a);\n",
            "print_r($a);\n",
            "print_r($a, false);\n",
        ] {
            assert_eq!(hits(p, body, None), at("debug/leftover", 2), "{body}");
        }
        for body in [
            "$s = print_r($a, true);\n",
            "$s = print_r($a, return: true);\n",
            "$s = 'var_dump($a)';\n",
            "// var_dump($a);\n",
        ] {
            assert!(hits(p, body, None).is_empty(), "{body}");
        }
    }

    #[test]
    fn assertion_drops_cover_phpunit_helpers_and_inline_failures() {
        let t = "tests/a-test.php";
        for (kept, dropped) in [
            ("$this->assertSame(1, 1);", "self::assertTrue(true);"),
            ("assert($a);", "assert($b);"),
            ("check($a, 'a');", "d1_php_check($b, 'b');"),
            ("autoSyncCheck($a, 'a');", "assert_line($b, 'b');"),
            (
                "verify($a, 'a');",
                "if (!$b) throw new RuntimeException('b');",
            ),
            (
                "check($a, 'a');",
                "if (!$b) { fwrite(STDERR, 'b'); exit(1); }",
            ),
            ("check($a, 'a');", "if (!$b) $fail('b');"),
            ("check($a, 'a');", "if (!$b) { $failed++; }"),
            (
                "check($a, 'a');",
                "try { b(); throw new E('no'); } catch (F $e) {}",
            ),
        ] {
            let after = format!("{kept}\n");
            let before = format!("{kept}\n{dropped}\n");
            assert_eq!(
                hits(t, &after, Some(&before)),
                at("test/assertion-removed", 1),
                "{dropped}"
            );
            assert!(hits(t, &before, Some(&after)).is_empty(), "added {dropped}");
            assert!(hits("api/a.php", &after, Some(&before)).is_empty());
        }
    }

    #[test]
    fn assertion_drop_names_the_test_method() {
        let before =
            "class T { function testA() { $this->assertSame(1, 1); $this->assertTrue($a); } }";
        let after = "class T { function testA() { $this->assertSame(1, 1); } }";
        assert_eq!(
            hits("tests/ATest.php", after, Some(before)),
            at("test/assertion-removed", 2)
        );
        // Non-failing control flow is not an assertion.
        assert!(
            hits(
                "tests/a-test.php",
                "a();\n",
                Some("if ($x) { b(); }\nif ($y) { exit(0); }\n")
            )
            .is_empty()
        );
    }

    #[test]
    fn inline_allow_with_reason_silences_ast_rules() {
        let p = "api/a.php";
        assert!(
            hits(
                p,
                "@unlink($f); // reviewgate:allow lint/suppression -- best-effort cleanup\n",
                None
            )
            .is_empty()
        );
        assert_eq!(
            hits(
                p,
                "@unlink($f); // reviewgate:allow lint/suppression --\n",
                None
            ),
            at("lint/suppression", 2)
        );
    }
}
