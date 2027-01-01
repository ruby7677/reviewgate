# reviewgate

English | [繁體中文](README.zh-TW.md)

A deterministic, zero-LLM **anti-divergence review gate** CLI written in Rust for AI coding agent workflows (Claude Code, Codex, Cursor, Gemini CLI, Antigravity).

> Born from the [bounded AI cross-review gate workflow](https://cisplatin.me/projects/ensage-tours): stop paying LLM tokens to re-review unchanged diffs, prevent scope creep into unrelated files, enforce a hard round cap, and surface shortcuts/weakened tests before a human reads a single line of diff.

---

## About This Fork

This is [ruby7677/reviewgate](https://github.com/ruby7677/reviewgate), a fork of [CypressKuo/reviewgate](https://github.com/CypressKuo/reviewgate) that adds PHP support. Shortcut rules for the original five languages are unchanged. Licensed under [MIT](LICENSE).

**Build from source to get PHP support** (`cargo install --path crates/cli`). The release binaries and the GitHub Action referenced below come from the upstream project and do not include it.

**PHP rules (`.php`)**

- `test/skipped` — `markTestSkipped(`, `markTestIncomplete(`, and `@group` / `#[Group]` names that are commonly excluded (`skip`, `slow`, `flaky`, ...)
- `test/assertion-removed` — in test files only: calls named like `assert*` / `check*` / `verify*` / `expect*`, plus hand-written `if (...) throw` / `exit(1)` failures
- `lint/suppression` — the `@` operator (except `@unlink` / `@rmdir` in test files), `phpcs:ignore`, `phpcs:disable`, `phpstan-ignore`, `@psalm-suppress`
- `err/swallowed` — `catch` blocks that are empty, comment-only, or only return `false` / `null`
- `stub/unimplemented` — functions that only throw "not implemented", plus leftover `die` anywhere and `exit` inside functions (test files, `tools/`, and files that check `PHP_SAPI` are exempt)
- `debug/leftover` — `var_dump(`, `print_r(` (unless it returns a string)

Paths containing `order` and `composer.lock` are also marked high-risk, for projects in any language.

**PHP limitations**

- **Deleting an entire test file does not trigger `test/assertion-removed`.** Assertion counts are only compared for files that still exist, in every language. Renaming a test file counts as deleting it. Check deleted and renamed test files by hand.
- Files listed under `Degraded inspection` (syntax errors, very deep nesting, unreadable source) were only partly checked. The marker does not change the verdict, even with `--strict`.

## What It Is

When AI coding agents touch dozens of files in a PR, reviewing everything line by line is slow and error-prone—and asking the agent "are you sure?" rarely catches skipped tests, swallowed errors, or scope drift.

`reviewgate` is a single, local Rust binary that sits **before** human or cross-model code review. It makes the bounded review loop deterministic, fast, and repeatable across **iOS (Swift), Android (Kotlin), TypeScript/JavaScript, Python, and Rust**—with no API keys, no network calls, and no LLM overhead.

## What It Does

1. **Canonical Diff Hash Dedup** — hashes the diff with SHA-256 (ignoring volatile `index <sha>..<sha>` lines). If nothing changed since the last review, it exits `0` with `skip` immediately.
2. **Hard Round Cap** — persists review state atomically in `.reviewgate/state.json`. Once `round > max_rounds`, it exits `2` (`human_handoff`) to stop infinite agent ping-pong and escalate to a human.
3. **3-Way Scope Triage & Risk Sorting** — classifies every changed file as `in-scope`, `adjacent`, or `out-of-scope`, elevates sensitive paths (auth, payments, schemas, `Info.plist`, `*.pbxproj`, `AndroidManifest.xml`, `build.gradle*`, lockfiles, CI workflows), and collapses large batches of low-risk media/asset files by default (use `--all` to expand).
4. **`tree-sitter` AST & Shortcut Detection** — scans added lines across Swift, Kotlin, TS/TSX/JS, Python, and Rust to flag:
   - `test/skipped` — `XCTSkip`, `.disabled(`, `@Ignore`, `@Disabled`, `it.skip(`, `test.skip(`, `@pytest.mark.skip`, `#[ignore]`
   - `test/assertion-removed` — per-function AST assertion count dropped compared to the base git revision (falling back to file-level totals for deleted test functions or top-level assertions) across `XCTAssert*`/`#expect`/`#require`, `assert*`/`verify`, `expect`/`assert`, `assert`/`self.assert*`/`pytest.raises`, and `assert*!`
   - `lint/suppression` — `swiftlint:disable`, `@Suppress(`, `@ts-ignore`, `@ts-nocheck`, `eslint-disable`, `biome-ignore`, `# noqa`, `# type: ignore`, `#[allow(`
   - `type/escape-hatch` — Swift `as!` / `try!`, Kotlin `!!`, TS `as any` / `: any`
   - `err/swallowed` — single-line and multi-line empty or comment-only `catch` / `except ...: pass` blocks (AST-backed)
   - `stub/unimplemented` — `fatalError(`, Kotlin `TODO(`, TS `throw new Error("Not implemented...")` (AST-backed), Python `raise NotImplementedError`, Rust `todo!()` / `unimplemented!()`
5. **Monorepo-Aware Ecosystem Adapters** — detects Swift/iOS, Kotlin/Android, TS/JS, Python, and Rust projects up to 2 directories deep (skipping `Pods`, `DerivedData`, `node_modules`, `build`, `target`), optionally runs native lint checks in each project's directory (`--run-checks`), and surfaces recommended diff-scoped mutation testing commands.
6. **Four Output Formats** — `terminal` (30-second human triage), `markdown` (PR comment with Mermaid risk graph), `json` (CI/tooling packet), and `agent` (compact feedback prompt for Claude Code × Codex loops).

## What It Does Not Do

A `proceed` verdict or `0 findings` only means none of `reviewgate`'s rules triggered—it is **not** a blanket stamp of approval:

- **Does not verify business logic or runtime correctness** — it cannot tell whether an algorithm matches product requirements or whether a change introduces a subtle logic bug.
- **Does not replace tests, coverage, or mutation testing** — it does not compile your app, run your test suite, or measure executed line coverage (`reviewgate adapters` only suggests the right tools to run).
- **Does not auto-fix code or invoke LLMs** — it stays offline with zero API keys; running a second reviewer model (e.g. Claude Code × Codex) happens outside the binary.
- **Does not catch semantic "weak tests" or cross-file duplication** — a test that always passes (e.g. `assertTrue(true)`) still counts as an assertion, and a helper re-implemented in another file is outside its single-file diff scope.
- **Does not guarantee zero false positives or zero misses** — it uses static `tree-sitter` AST patterns rather than a full compiler or type checker, so dynamic dispatch, macros, custom test wrappers, and unusual framework APIs may slip past it.
- **Does not poll in the background** — it only runs when invoked manually, through `/reviewgate`, or from a git hook / CI event.

## How It Works

```mermaid
flowchart LR
  A["git diff / PR"] --> B["1. Parse & Canonical Hash<br/>(--no-textconv --no-renames)"]
  B -- "hash unchanged / empty" --> S["SKIP (exit 0)"]
  B -- "round > max_rounds" --> H["HUMAN HANDOFF (exit 2)"]
  B -- "new diff" --> C["2. Scope Triage & Risk Sort<br/>(in-scope / adjacent / out-of-scope)"]
  C --> D["3. tree-sitter AST + Shortcut Scan<br/>(mask strings/comments, diff assertions)"]
  D --> E["4. Optional Adapter Lint Checks<br/>(--run-checks)"]
  E --> F["terminal / markdown / json / agent"]
```

Key engineering choices:

- **AST span masking, not naive regex** — for files present on disk, `tree-sitter` generates two line-preserving masked views: `code_only` (both strings and comments blanked with spaces) and `no_strings` (only strings blanked so comment directives like `// @ts-ignore` remain detectable). Strings like `t.contains("#[ignore")` never trigger false positives.
- **Fast by avoiding wasted work** — passes `--no-textconv --no-renames` to `git diff` (avoiding Git's O(N²) similarity rename scan across large sets of binary assets), skips `tree-sitter` and disk reads on unsupported file types, and skips `git show <base>:<path>` whenever a file has zero deleted lines.
- **Explicit, reasoned escape hatch** — legitimate shortcuts can be silenced only with a non-empty reason on the same line or a standalone comment directly above:
  ```ts
  const raw = sdkPayload as any; // reviewgate:allow type/escape-hatch -- untyped vendor SDK boundary
  ```
- **Strict Rust hygiene** — `edition = "2024"`, `#![forbid(unsafe_code)]`, `#![deny(clippy::unwrap_used, clippy::expect_used)]`, atomic state writes (temp file + rename), and `lto = "thin"` + `strip = true` release profile.

## Real-World Benchmarks & Validation

All numbers below are real local measurements on Apple Silicon (macOS), run with `--dry-run` against production/personal git repositories.

### Optimization Before vs. After (5 runs, median)

Measured on a real **iOS + Android + Firebase Functions monorepo** (`HEAD~20` = **331 files**, **+2,455 / -189 lines**, including 310 binary media/asset files):

| Command | Before | After | Speedup |
|---|---:|---:|---:|
| `reviewgate adapters` | 10.9 ms | **3.7 ms** | **2.9×** |
| `reviewgate check` (empty diff) | 12.4 ms | **9.7 ms** | 1.3× |
| `reviewgate check --base HEAD~1` (1 file) | 16.7 ms | **11.4 ms** | 1.5× |
| `reviewgate check --base HEAD~5` (25 files) | 131.2 ms | **95.3 ms** | 1.4× |
| `reviewgate check --base HEAD~20` (331 files, AST) | 1,240.7 ms | **334.0 ms** | **3.7×** |
| `reviewgate check --base HEAD~20 --format agent` | 1,251.8 ms | **334.3 ms** | **3.7×** |
| *Baseline: raw `git diff -U0 HEAD~20`* | *1,033.9 ms* | ***187.6 ms*** | ***5.5×*** |

> **Real detections on that `HEAD~20` diff:** detected all 3 nested adapters (`android/settings.gradle.kts`, `ios/*.xcodeproj`, `firebase/functions/package.json`), elevated 3 high-risk config files (CI workflow, `build.gradle.kts`, `project.pbxproj`), collapsed 313 low-risk/asset files in terminal output (310 in `agent` format), and surfaced 2 verified findings: `// swiftlint:disable:next function_body_length` and a test assertion drop (`assertions: 31 -> 30`).

### Validation Across 10 Real Repositories

Across **10 repositories** (**822 files**, **+32,883 / -1,919 lines** total) — **0 crashes, 0 false positives** after AST span masking:

| Repository type | Diff range | Wall time | Detected adapters | Files (+ / -) | High-risk | Findings |
|---|---|---:|---|---|---:|---:|
| `reviewgate` (self-check, `--strict --run-checks`) | `e5eb88e` | — | `rust` (clippy PASS) | 19 (+4,289 / -0) | 1 | 0 |
| iOS + Android + Firebase monorepo | `HEAD~20` | 334.0 ms | `android-kotlin`, `ios-swift`, `typescript-js` | 331 (+2,455 / -189) | 3 | 2 (real) |
| TS / Next.js blog | `HEAD~10` | 57.6 ms | `typescript-js` | 9 (+1,062 / -131) | 0 | 0 |
| Web + iOS app A | `HEAD~10` | 42.8 ms | `typescript-js`, `ios-swift` | 25 (+169 / -125) | 0 | 0 |
| Web + iOS app B | `HEAD~10` | 44.4 ms | `typescript-js`, `ios-swift` | 15 (+918 / -58) | 0 | 0 |
| TypeScript app | `HEAD~3` | 25.3 ms | `typescript-js` | 21 (+1,580 / -36) | 3 | 0 |
| Static docs / support site | `HEAD~10` | 18.9 ms | none | 33 (+1,002 / -55) | 0 | 0 |
| Python utility scripts (no `pyproject.toml`) | `HEAD~10` | 57.7 ms | none | 136 (+5,045 / -189) | 0 | 0 |
| Godot game repo (w/ TS helper scripts) | `HEAD~10` | 112.1 ms | none | 214 (+13,425 / -714) | 1 | 1 (real)* |
| macOS Swift app | `HEAD~10` | 109.1 ms | `ios-swift` | 19 (+2,938 / -422) | 1 | 0 |

*\*Verified true positive: a multi-line comment-only `catch` block (`// A failed acquisition has no lock to release.`), which is exactly the kind of intentional suppression meant to be annotated with `reviewgate:allow err/swallowed -- <reason>`.*

- **Self-hosting catch:** running `reviewgate` against its own initial commit originally produced 6 false positives on string literals inside `crates/core/src/shortcuts.rs` (e.g. `t.contains("#[ignore")`). Upgrading from line-level filtering to `tree-sitter` span masking reduced those false positives to **0**.
- **Release binary size:** `27 MB` (includes 5 statically linked `tree-sitter` C grammars: Swift, Kotlin, TypeScript/TSX, Python, Rust).

## Use Cases

- **Triage AI-generated PRs in seconds** — skip straight to `HIGH` risk files, `out-of-scope` edits, and shortcut findings instead of reading hundreds of unchanged or asset lines.
- **Stop agent review loops from diverging** — give Claude Code × Codex a shared `IN_SCOPE` boundary, a canonical diff hash (no duplicate rounds), and a hard `max_rounds` cutoff.
- **Catch weakened tests early** — flag newly added `.skip` / `#[ignore]` / `XCTSkip` and AST assertion drops (`31 -> 30`) before trusting a green build.
- **Surface diff-scoped mutation testing** — use `reviewgate adapters` to grab the right mutation testing command for your stack (`xcmutate`, `Mutflow`/`PITest`, `Stryker`, `mutmut`, `cargo mutants --in-diff`) when you want to verify tests actually catch bugs.
- **Generate PR review summaries in CI** — pipe `--format markdown` directly into a pull request comment with a color-coded Mermaid risk graph.

## Demo: Proof of Detection

A clean pass only matters if the tool actually catches violations. Run [`./demo/run.sh`](demo/run.sh) (also verified in CI) to spin up a temporary git repo across **Swift, Kotlin, TypeScript, Python, and Rust** with intentional violations *and* false-positive guards (strings containing `#[ignore]` / `todo!()`, a properly handled `catch`, and a justified `reviewgate:allow`):

```bash
DEMO_VERIFY=1 ./demo/run.sh
```

```text
reviewgate [BLOCKED]  round 1/2  hash cafb9bb6b798
  Blocked on round 1/2: 1 out-of-scope, 13 shortcut finding(s), 0 failed check(s).

Files (7 total, +47 -7 | in-scope: 5, adjacent: 1, out-of-scope: 1, high-risk: 5)
  [HIGH] [out-of-scope] ios/App/Info.plist (+1/-1) (outside declared scope, sensitive or config path)
  [HIGH] [adjacent    ] tests/BillingTests.swift (+1/-1) (matches adjacent scope pattern, sensitive or config path)
  ...

Shortcut findings (13)
  [ERR ] src/billing.swift:8  [err/swallowed] } catch {
  [WARN] src/billing.swift:22 [type/escape-hatch] let tok = raw as! String
  [WARN] src/checkout.ts:2    [lint/suppression] // @ts-ignore
  [ERR ] src/checkout.ts:5    [err/swallowed] } catch (err) {
  [WARN] src/checkout.ts:10   [stub/unimplemented] throw new Error('Not implemented yet')
  [ERR ] src/lib.rs:6         [test/skipped] #[ignore]
  [WARN] src/lib.rs:8         [stub/unimplemented] todo!()
  [WARN] src/payment.kt:1     [lint/suppression] @Suppress("UNCHECKED_CAST")
  [WARN] src/payment.kt:3     [type/escape-hatch] val name = user!!
  [WARN] src/payment.kt:4     [stub/unimplemented] TODO("handle refund flow")
  [ERR ] src/sync.py:1        [test/skipped] @pytest.mark.skip(reason="flaky")
  [ERR ] src/sync.py:5        [err/swallowed] except Exception:
  [ERR ] tests/BillingTests.swift:2 [test/assertion-removed] testRefund: assertions 2 -> 1

PASS: demo proof-of-detection verified (13 true positives, 0 false positives)
```

Notice `tests/BillingTests.swift` keeps the same file-wide total (`3 -> 3`), yet `reviewgate` still flags `testRefund: assertions 2 -> 1`. See [`demo/README.md`](demo/README.md) for the full breakdown.

## Usage

### Install

```bash
cargo install --path crates/cli
```

### Common Commands

```bash
# Create a starter reviewgate.toml in your repository
reviewgate init

# Check uncommitted changes against HEAD (default: terminal format)
reviewgate check

# Enforce a task scope and feed compact output back to an AI agent
reviewgate check --base origin/main --scope "ios/App/Profile/**" --format agent --strict

# Generate a PR-ready Markdown summary with a Mermaid risk graph
reviewgate check --base origin/main --format markdown

# Check staged changes without updating .reviewgate/state.json
reviewgate check --staged --dry-run

# Expand all low-risk and media/asset files in terminal output
reviewgate check --base origin/main --all

# Detect ecosystems (including nested monorepos) and print mutation test commands
reviewgate adapters --base origin/main

# Run auto-detected lint checks inside each subproject directory
reviewgate check --base origin/main --run-checks

# Reset diff hash and round counter when starting a new task or PR
reviewgate reset
```

### Example `agent` Output

*(Paths generalized from a real run)*

```text
REVIEWGATE_VERDICT=proceed
ROUND=1/2
DIFF_HASH=47e35645f861
ACTION=Review ONLY in-scope files. Treat adjacent files as context only. Do NOT modify out-of-scope files.
IN_SCOPE:
- .github/workflows/ios-ci.yml
- android/app/build.gradle.kts
- ios/App.xcodeproj/project.pbxproj
- ...
- (310 media/asset file(s) omitted)
SHORTCUT_FINDINGS:
- ios/App/Data/DemoSeeder.swift:135 [lint/suppression] // swiftlint:disable:next function_body_length
- ios/AppUITests/AppScreenshotTests.swift:311 [test/assertion-removed] assertions: 31 -> 30
```

### GitHub Action

Drop this into `.github/workflows/reviewgate.yml` to post and update a single sticky PR summary comment (with Mermaid risk graph):

```yaml
name: reviewgate
on: [pull_request]
permissions:
  contents: read
  pull-requests: write
jobs:
  reviewgate:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
        with:
          fetch-depth: 0
      - uses: CypressKuo/reviewgate@v0.2.0
        with:
          strict: "false"
          post_comment: "true"
```

### Exit Codes

| Code | Verdict | Meaning |
|---:|---|---|
| `0` | `skip` / `proceed` | Unchanged/empty diff (skipped) or safe to proceed to bounded cross-review |
| `1` | `blocked` | Out-of-scope changes / shortcut findings (under `--strict` or config) or failed lint check |
| `2` | `human_handoff` | Exceeded `max_rounds`; stop looping and hand off to a human |
| `3` | error | Configuration, git, or I/O error |

### Configuration (`reviewgate.toml`)

Run `reviewgate init` or copy [`reviewgate.example.toml`](reviewgate.example.toml) to configure:

- `max_rounds` (default: `2`)
- `fail_on_out_of_scope` / `fail_on_shortcuts` (default: `false`; override with `--strict`)
- `[scope]` (`include`, `adjacent` globs)
- `[risk]` (extra `high` / `low` globs merged with built-in defaults)
- `[shortcuts]` (`enabled`, `ignore_rules`, `ignore_paths`)
- `[adapters]` (toggle `ios`, `android`, `typescript`, `python`, `rust`)

### Detected Ecosystem Adapters

| Ecosystem | Markers (depth ≤ 2) | Recommended Diff Mutation Tool |
|---|---|---|
| iOS (Swift) | `Package.swift`, `*.xcworkspace`, `*.xcodeproj` | `xcmutate --since <base>` |
| Android (Kotlin) | `settings.gradle.kts`, `build.gradle.kts`, `build.gradle` | `Mutflow` (K2 plugin) or `PITest` |
| TypeScript / JS | `package.json` | `npx stryker run --incremental` |
| Python | `pyproject.toml`, `setup.py` | `mutmut run` |
| Rust | `Cargo.toml` | `cargo mutants --in-diff <(git diff <base>)` |

## Agent Skill (`SKILL.md`)

A portable [`skills/reviewgate/SKILL.md`](skills/reviewgate/SKILL.md) binds cross-review loops directly to `reviewgate`'s exit codes and verdicts across Claude Code, Codex, Cursor, Gemini CLI, and Antigravity:

```bash
# Claude Code
ln -s "$(pwd)/skills/reviewgate" ~/.claude/skills/reviewgate

# Antigravity / Gemini config
ln -s "$(pwd)/skills/reviewgate" ~/.gemini/config/skills/reviewgate
```

Practical notes:

- **Event-driven, no polling**: `reviewgate` never runs in the background or loops indefinitely. Invoke `/reviewgate` (pass `--scope` and `--base` when known, and run `reviewgate reset` before a new task), or trigger it via a git `pre-commit` hook, agent Stop hook, or CI.
- **Explicit second-model handoff**: `SKILL.md` does not hardcode a specific reviewer CLI. When you want a cross-review (e.g. Claude Code × Codex), ask the agent to invoke the second reviewer; it will pass only the `IN_SCOPE` diff and the `reviewgate` output packet.

## Limitations & Trade-offs

- **`--no-renames` in `git diff`**: trades rename detection for a ~5.5× speedup on repos with hundreds of binary assets. Renamed files appear as delete + add while preserving canonical hashing and rule checks.
- **Per-function assertion tracking**: `test/assertion-removed` compares AST assertion counts per named test/function (falling back to file-level totals when a test function is deleted or assertions sit at top level). Refactoring assertions into a shared helper can still trigger a warning; annotate with `reviewgate:allow test/assertion-removed -- <reason>`.
- **Adapter detection depth**: scans up to 2 subdirectories deep and selects one primary marker per ecosystem.
- **Not a replacement for tests or coverage**: `reviewgate` is a fast pre-review gate; pair it with real test suites and diff-scoped mutation testing for behavioral confidence.

## Architecture

```text
reviewgate/
├── Cargo.toml                  # Workspace config, shared lints, release LTO/strip profile
├── crates/
│   ├── core/                   # Pure library (no CLI deps)
│   │   └── src/
│   │       ├── adapters.rs     # Monorepo ecosystem detection & lint runner
│   │       ├── ast.rs          # tree-sitter span masking, multi-line catch, assertion diff
│   │       ├── config.rs       # TOML config loading & validation
│   │       ├── diff.rs         # git diff -U0 parser, canonical SHA-256 hash, git show
│   │       ├── engine.rs       # Gate orchestration & verdict logic
│   │       ├── report.rs       # GateReport, Verdict, exit codes
│   │       ├── shortcuts.rs    # Diff-only rule scanner & reasoned allow-comment handling
│   │       ├── state.rs        # Atomic .reviewgate/state.json persistence
│   │       └── triage.rs       # 3-way scope & risk classification
│   └── cli/                    # Thin clap CLI (terminal, markdown, json, agent renderers)
└── skills/reviewgate/          # Portable SKILL.md for AI coding agents
```

## Development

```bash
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```
