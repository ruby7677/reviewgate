use assert_cmd::Command;
use predicates::prelude::*;

#[test]
fn check_triages_scope_skips_dup_and_hands_off() -> Result<(), Box<dyn std::error::Error>> {
    let tmp = tempfile::tempdir()?;
    let diff_path = tmp.path().join("change.diff");

    std::fs::write(tmp.path().join("Package.swift"), "// swift package\n")?;
    std::fs::write(
        &diff_path,
        "\
diff --git a/ios/App/Profile.swift b/ios/App/Profile.swift
index 1111111..2222222 100644
--- a/ios/App/Profile.swift
+++ b/ios/App/Profile.swift
@@ -1,0 +1,1 @@
+let name = raw as! String
diff --git a/ios/App/Info.plist b/ios/App/Info.plist
index 1111111..2222222 100644
--- a/ios/App/Info.plist
+++ b/ios/App/Info.plist
@@ -1,0 +1,1 @@
+<key>Test</key>
",
    )?;

    // Round 1 with explicit scope -> Proceed, flags Info.plist out-of-scope and as! shortcut
    let mut cmd = Command::cargo_bin("reviewgate")?;
    cmd.args([
        "--repo",
        tmp.path().to_str().unwrap_or("."),
        "check",
        "--diff-file",
        diff_path.to_str().unwrap_or("."),
        "--scope",
        "ios/App/Profile.swift",
        "--format",
        "agent",
    ]);
    cmd.assert()
        .success()
        .stdout(predicate::str::contains("REVIEWGATE_VERDICT=proceed"))
        .stdout(predicate::str::contains("ROUND=1/2"))
        .stdout(predicate::str::contains("ios/App/Info.plist"))
        .stdout(predicate::str::contains("type/escape-hatch"));

    // Identical diff -> Skip (0 token waste)
    let mut cmd_dup = Command::cargo_bin("reviewgate")?;
    cmd_dup.args([
        "--repo",
        tmp.path().to_str().unwrap_or("."),
        "check",
        "--diff-file",
        diff_path.to_str().unwrap_or("."),
    ]);
    cmd_dup
        .assert()
        .success()
        .stdout(predicate::str::contains("[SKIP]"));

    // Round 2 (new diff) with --strict -> Blocked (exit 1)
    std::fs::write(
        &diff_path,
        "\
diff --git a/ios/App/Profile.swift b/ios/App/Profile.swift
index 2222222..3333333 100644
--- a/ios/App/Profile.swift
+++ b/ios/App/Profile.swift
@@ -1,0 +1,1 @@
+let ok = true
diff --git a/ios/App/Info.plist b/ios/App/Info.plist
index 2222222..3333333 100644
--- a/ios/App/Info.plist
+++ b/ios/App/Info.plist
@@ -1,0 +1,1 @@
+<key>Test2</key>
",
    )?;
    let mut cmd_r2 = Command::cargo_bin("reviewgate")?;
    cmd_r2.args([
        "--repo",
        tmp.path().to_str().unwrap_or("."),
        "check",
        "--diff-file",
        diff_path.to_str().unwrap_or("."),
        "--scope",
        "ios/App/Profile.swift",
        "--strict",
    ]);
    cmd_r2
        .assert()
        .code(1)
        .stdout(predicate::str::contains("[BLOCKED]"));

    // Round 3 -> HumanHandoff (exit 2)
    std::fs::write(
        &diff_path,
        "\
diff --git a/ios/App/Profile.swift b/ios/App/Profile.swift
index 3333333..4444444 100644
--- a/ios/App/Profile.swift
+++ b/ios/App/Profile.swift
@@ -1,0 +1,1 @@
+let final_val = true
",
    )?;
    let mut cmd_r3 = Command::cargo_bin("reviewgate")?;
    cmd_r3.args([
        "--repo",
        tmp.path().to_str().unwrap_or("."),
        "check",
        "--diff-file",
        diff_path.to_str().unwrap_or("."),
        "--format",
        "markdown",
    ]);
    cmd_r3
        .assert()
        .code(2)
        .stdout(predicate::str::contains("human_handoff"))
        .stdout(predicate::str::contains("```mermaid"));

    // Adapters detects iOS
    let mut cmd_adapters = Command::cargo_bin("reviewgate")?;
    cmd_adapters.args(["--repo", tmp.path().to_str().unwrap_or("."), "adapters"]);
    cmd_adapters
        .assert()
        .success()
        .stdout(predicate::str::contains("ios-swift"))
        .stdout(predicate::str::contains("xcmutate"));

    // Reset clears state
    let mut cmd_reset = Command::cargo_bin("reviewgate")?;
    cmd_reset.args(["--repo", tmp.path().to_str().unwrap_or("."), "reset"]);
    cmd_reset
        .assert()
        .success()
        .stdout(predicate::str::contains("Reset reviewgate state."));

    Ok(())
}

#[test]
fn staged_mode_inspects_git_index_blob_not_unstaged_worktree()
-> Result<(), Box<dyn std::error::Error>> {
    let tmp = tempfile::tempdir()?;
    let run_git = |args: &[&str]| -> Result<(), Box<dyn std::error::Error>> {
        let status = std::process::Command::new("git")
            .current_dir(tmp.path())
            .args(args)
            .status()?;
        assert!(status.success(), "git {args:?} failed");
        Ok(())
    };

    run_git(&["init", "-b", "main"])?;
    run_git(&["config", "user.email", "test@example.com"])?;
    run_git(&["config", "user.name", "Test"])?;

    let test_file = tmp.path().join("math_test.rs");
    std::fs::write(
        &test_file,
        "#[test]\nfn adds() {\n    assert_eq!(1 + 1, 2);\n    assert!(true);\n}\n",
    )?;
    run_git(&["add", "math_test.rs"])?;
    run_git(&["commit", "-m", "init"])?;

    // Stage a version with 1 assertion removed
    std::fs::write(
        &test_file,
        "#[test]\nfn adds() {\n    assert_eq!(1 + 1, 2);\n}\n",
    )?;
    run_git(&["add", "math_test.rs"])?;

    // Restore the second assertion in the working tree ONLY (unstaged)
    std::fs::write(
        &test_file,
        "#[test]\nfn adds() {\n    assert_eq!(1 + 1, 2);\n    assert!(true);\n}\n",
    )?;

    let mut cmd = Command::cargo_bin("reviewgate")?;
    cmd.args([
        "--repo",
        tmp.path().to_str().unwrap_or("."),
        "check",
        "--staged",
        "--dry-run",
        "--format",
        "agent",
    ]);
    cmd.assert()
        .success()
        .stdout(predicate::str::contains("test/assertion-removed"))
        .stdout(predicate::str::contains("adds: assertions 2 -> 1"));

    Ok(())
}

#[test]
fn degraded_php_is_reported_in_every_format_without_blocking()
-> Result<(), Box<dyn std::error::Error>> {
    let tmp = tempfile::tempdir()?;
    let deep = format!("$a = {}1{};", "(".repeat(100_000), ")".repeat(100_000));
    std::fs::write(tmp.path().join("deep.php"), format!("<?php\n{deep}\n"))?;
    std::fs::write(tmp.path().join("ok.php"), "<?php\n$a = 1;\n")?;
    let diff_path = tmp.path().join("change.diff");
    std::fs::write(
        &diff_path,
        "\
diff --git a/deep.php b/deep.php
new file mode 100644
--- /dev/null
+++ b/deep.php
@@ -0,0 +1,1 @@
+<?php
diff --git a/ok.php b/ok.php
new file mode 100644
--- /dev/null
+++ b/ok.php
@@ -0,0 +1,1 @@
+<?php
",
    )?;

    for (format, marker) in [
        ("terminal", "[DEGR] deep.php"),
        ("markdown", "#### Degraded inspection"),
        ("json", "\"degraded\""),
        ("agent", "DEGRADED ("),
    ] {
        let mut cmd = Command::cargo_bin("reviewgate")?;
        cmd.args([
            "--repo",
            tmp.path().to_str().unwrap_or("."),
            "check",
            "--diff-file",
            diff_path.to_str().unwrap_or("."),
            "--dry-run",
            "--strict",
            "--format",
            format,
        ]);
        cmd.assert()
            .success()
            .stdout(predicate::str::contains(marker))
            .stdout(predicate::str::contains("AST unavailable").count(1));
    }
    Ok(())
}
