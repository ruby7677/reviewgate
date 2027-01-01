# reviewgate

[English](README.md) | 繁體中文

一個用 Rust 寫的確定性 AI 程式碼審查閘門 CLI，全程不呼叫 LLM、不用 API key，也不連網。它搭配 Claude Code、Codex、Cursor、Gemini CLI 或 Antigravity 使用，在進入人工或交叉審查前先做一次快速篩檢。

這個專案源自 [ensage Tours 的「防發散」AI 交叉審查閘門流程](https://cisplatin.me/projects/ensage-tours)，把原本寫在 prompt 裡的規則搬進本機 binary：沒變動的 diff 不重審、超過輪數上限就停下來交給人看、擋下範圍外修改，並提前抓出被略過或削弱的測試。

---

## 關於這個 fork

這裡是 [ruby7677/reviewgate](https://github.com/ruby7677/reviewgate)，fork 自 [CypressKuo/reviewgate](https://github.com/CypressKuo/reviewgate)，加上了 PHP 支援。原有五種語言的捷徑規則沒有改動。採用 [MIT](LICENSE) 授權。

**要使用 PHP 支援，請從原始碼編譯**（`cargo install --path crates/cli`）。下文提到的預編譯封裝與 GitHub Action 來自上游專案，不含 PHP 支援。

**PHP 規則（`.php`）**

- `test/skipped`：`markTestSkipped(`、`markTestIncomplete(`，以及常被排除的 `@group` / `#[Group]` 名稱（`skip`、`slow`、`flaky` 等）
- `test/assertion-removed`：只看測試檔，計算名稱類似 `assert*` / `check*` / `verify*` / `expect*` 的呼叫，以及自寫的 `if (...) throw`、`exit(1)` 失敗判斷
- `lint/suppression`：`@` 運算子（測試檔中的 `@unlink`、`@rmdir` 除外）、`phpcs:ignore`、`phpcs:disable`、`phpstan-ignore`、`@psalm-suppress`
- `err/swallowed`：空的、只有註解，或只回傳 `false` / `null` 的 `catch` 區塊
- `stub/unimplemented`：只拋出「not implemented」的函式、任何位置殘留的 `die`，以及函式內的 `exit`（測試檔、`tools/` 與有檢查 `PHP_SAPI` 的檔案除外）
- `debug/leftover`：`var_dump(`、`print_r(`（回傳字串的用法除外）

路徑含 `order` 的檔案與 `composer.lock` 也會標為高風險，不限專案語言。

**PHP 的限制**

- **刪除整個測試檔不會觸發 `test/assertion-removed`。** 所有語言都一樣，只有檔案還在時才會比對 assertion 數量；測試檔改名也視同刪除。被刪除或改名的測試檔請人工確認。
- 列在 `Degraded inspection` 的檔案（語法錯誤、巢狀過深或無法讀取）只檢查了一部分。這個標記不影響判斷結果，加上 `--strict` 也一樣。

## 它是什麼

AI coding agent 一次改動數十個檔案時，逐行審 PR 很花時間，而且直接問 agent「確定沒問題嗎」通常抓不到被 skip 的測試、靜默吞掉的錯誤或範圍外重構。

`reviewgate` 會插在人工審查與雙模型交叉審查之前，支援 iOS（Swift）、Android（Kotlin）、TypeScript/JavaScript、Python 和 Rust。只要在本機跑一條指令，就能拿到一致且可重複的判斷結果。

## 它能做到什麼

1. **Canonical Diff Hash 去重**：對 diff 計算 SHA-256（略過每次都會變動的 `index <sha>..<sha>` 行）。如果內容跟上一輪審查一樣，直接回傳 `skip`（exit code `0`），不浪費 token 與輪數。
2. **硬性輪數上限**：把審查狀態以原子寫入存進 `.reviewgate/state.json`。一旦 `round > max_rounds`，就回傳 `human_handoff`（exit code `2`），停止自動來回修改並交回人工判斷。
3. **範圍三分類與風險排序**：把變更檔案分成 `in-scope`、`adjacent`、`out-of-scope`，同時把敏感或設定類檔案（驗證、金流、schema、`Info.plist`、`*.pbxproj`、`AndroidManifest.xml`、`build.gradle*`、lockfile、CI workflow）排在最前面。大量低風險圖片或影音檔預設會折疊，需要時再加 `--all` 展開。
4. **`tree-sitter` AST 與捷徑偵測**：針對 Swift、Kotlin、TS/TSX/JS、Python 和 Rust 的新增行檢查下列規則：
   - `test/skipped`：`XCTSkip`、`.disabled(`、`@Ignore`、`@Disabled`、`it.skip(`、`test.skip(`、`@pytest.mark.skip`、`#[ignore]`
   - `test/assertion-removed`：以測試函式為單位比對 base git revision 與目前檔案的 AST assertion 數量（若整支測試函式被刪除或為頂層 assertion，則退回檔案總數比對；支援 `XCTAssert*`/`#expect`/`#require`、`assert*`/`verify`、`expect`/`assert`、`assert`/`self.assert*`/`pytest.raises`、`assert*!`）
   - `lint/suppression`：`swiftlint:disable`、`@Suppress(`、`@ts-ignore`、`@ts-nocheck`、`eslint-disable`、`biome-ignore`、`# noqa`、`# type: ignore`、`#[allow(`
   - `type/escape-hatch`：Swift `as!` / `try!`、Kotlin `!!`、TS `as any` / `: any`
   - `err/swallowed`：單行與跨行的空 `catch` / `except ...: pass` 或純註解 `catch` 區塊（由 AST 判斷）
   - `stub/unimplemented`：`fatalError(`、Kotlin `TODO(`、TS `throw new Error("Not implemented...")`（由 AST 判斷）、Python `raise NotImplementedError`、Rust `todo!()` / `unimplemented!()`
5. **支援巢狀 monorepo 的生態系 adapter**：自動往下掃描最多 2 層子目錄偵測 Swift/iOS、Kotlin/Android、TS/JS、Python 與 Rust 專案（會跳過 `Pods`、`DerivedData`、`node_modules`、`build`、`target`）。加 `--run-checks` 可在各自子目錄執行原生 lint，也能列出對應的 diff 突變測試指令。
6. **四種輸出格式**：`terminal`（給人快速掃過）、`markdown`（含 Mermaid 風險圖，可直接貼到 PR 留言）、`json`（給 CI 或腳本串接），以及 `agent`（壓縮後的回饋文字，適合丟回 Claude Code × Codex 迴圈）。

## 它不能做到什麼

回傳 `proceed` 或 `0 findings` 只代表沒有命中 `reviewgate` 的規則，不代表程式碼沒有問題：

- **不能驗證商業邏輯或執行期正確性**：它看不出改動有沒有符合產品需求，也抓不到隱蔽的邏輯 bug。
- **不能取代測試、覆蓋率或突變測試**：它不會編譯專案、不會跑測試套件，也不會量測實際執行到的行覆蓋率；`reviewgate adapters` 只會列出建議執行的工具指令。
- **不會自動改 code，也不會呼叫 LLM**：全程離線執行、不用 API key；若要啟動第二個審查模型（如 Claude Code × Codex），需要由你或 agent 端另外觸發。
- **抓不到語意層級的「假測試」或跨檔案重複實作**：像 `assertTrue(true)` 這類沒有驗證力的 assertion 仍會被算成一個 assertion；在別的檔案重複寫了類似 helper 也不在目前的單檔 diff 檢查範圍內。
- **不保證零誤報或零漏報**：底層是靜態 `tree-sitter` AST 與規則檢查，不是完整的編譯器或型別檢查器，遇到動態派發、複雜巨集、自訂錯誤處理 wrapper 或少見的測試 API 時可能漏抓或需要以 `reviewgate:allow` 標註例外。
- **不會在背景輪詢**：只在手動執行、透過 `/reviewgate` 觸發，或掛進 git hook / CI 時跑一次。

## 怎麼做到的

```mermaid
flowchart LR
  A["git diff / PR"] --> B["1. 解析 diff 與計算 Hash<br/>(--no-textconv --no-renames)"]
  B -- "hash 未變 / 空 diff" --> S["SKIP (exit 0)"]
  B -- "超過 max_rounds" --> H["HUMAN HANDOFF (exit 2)"]
  B -- "有新變更" --> C["2. 範圍三分類與風險排序<br/>(in-scope / adjacent / out-of-scope)"]
  C --> D["3. tree-sitter AST 與捷徑掃描<br/>(遮罩字串/註解、比對 assertion)"]
  D --> E["4. 選用原生 lint 檢查<br/>(--run-checks)"]
  E --> F["terminal / markdown / json / agent"]
```

幾個關鍵實作選擇：

- **AST 區間遮罩，而非只用正則或行級過濾**：檔案存在本機時，`tree-sitter` 會產生兩份保留原始行號的遮罩文字：`code_only`（字串和註解都換成空白）與 `no_strings`（只把字串換成空白，保留註解讓 `// @ts-ignore` 這類指令仍能被偵測）。像 `t.contains("#[ignore")` 這種字串字面值就不會誤報。
- **避開不必要的 git 與磁碟工作**：`git diff` 加上 `--no-textconv --no-renames`，避開大量二進位素材檔觸發 git 預設的 O(N²) 改名比對；非支援語言的檔案不會讀取磁碟也不跑 `tree-sitter`；沒有刪除行（`removed_count == 0`）的檔案則不呼叫 `git show`。
- **必須附理由的逃生門**：刻意留下的例外可以在同行或上一行的獨立註解加上原因，缺少原因就不會放行：
  ```ts
  const raw = sdkPayload as any; // reviewgate:allow type/escape-hatch -- untyped vendor SDK boundary
  ```
- **Rust 工程約束**：採用 `edition = "2024"`、`#![forbid(unsafe_code)]`、`#![deny(clippy::unwrap_used, clippy::expect_used)]`，狀態檔使用暫存檔加 `rename` 原子寫入，release profile 開啟 `lto = "thin"` 與 `strip = true`。

## 真實數據與驗證結果

以下數據全部來自 Apple Silicon（macOS）本機實測，使用 `--dry-run` 跑在真實的 git repo 上。

### 優化前後耗時對照（5 次執行中位數）

測試對象是一個包含 iOS、Android 與 Firebase Functions 的 monorepo（`HEAD~20`，共 **331 個檔案、+2,455 / -189 行**，其中 310 個為二進位圖片或影音檔）：

| 指令 | 優化前 | 優化後 | 加速幅度 |
|---|---:|---:|---:|
| `reviewgate adapters` | 10.9 ms | **3.7 ms** | **2.9×** |
| `reviewgate check`（空 diff） | 12.4 ms | **9.7 ms** | 1.3× |
| `reviewgate check --base HEAD~1`（1 檔） | 16.7 ms | **11.4 ms** | 1.5× |
| `reviewgate check --base HEAD~5`（25 檔） | 131.2 ms | **95.3 ms** | 1.4× |
| `reviewgate check --base HEAD~20`（331 檔，含 AST） | 1,240.7 ms | **334.0 ms** | **3.7×** |
| `reviewgate check --base HEAD~20 --format agent` | 1,251.8 ms | **334.3 ms** | **3.7×** |
| *對照：單跑 `git diff -U0 HEAD~20`* | *1,033.9 ms* | ***187.6 ms*** | ***5.5×*** |

在該筆 `HEAD~20` diff 中，`reviewgate` 偵測到 3 個巢狀子專案（`android/settings.gradle.kts`、`ios/*.xcodeproj`、`firebase/functions/package.json`），把 3 個高風險檔案（CI workflow、`build.gradle.kts`、`project.pbxproj`）排到最前，將 313 個低風險或素材檔折疊（`agent` 格式折疊 310 個），並抓出 2 筆實際問題：`// swiftlint:disable:next function_body_length`，以及測試 assertion 數量從 `31` 掉到 `30`。

### 10 個真實專案驗證

共掃描 **10 個 repo（822 個檔案、+32,883 / -1,919 行）**，在導入 AST 區間遮罩後結果為 **0 崩潰、0 誤報**：

| 專案類型 | Diff 範圍 | 耗時 | 偵測到的 adapters | 檔案數（+ / -） | 高風險 | Findings |
|---|---|---:|---|---|---:|---:|
| `reviewgate`（自我檢查，`--strict --run-checks`） | `e5eb88e` | — | `rust`（clippy 通過） | 19 (+4,289 / -0) | 1 | 0 |
| iOS + Android + Firebase monorepo | `HEAD~20` | 334.0 ms | `android-kotlin`, `ios-swift`, `typescript-js` | 331 (+2,455 / -189) | 3 | 2（真實命中） |
| TS / Next.js 部落格 | `HEAD~10` | 57.6 ms | `typescript-js` | 9 (+1,062 / -131) | 0 | 0 |
| Web + iOS App A | `HEAD~10` | 42.8 ms | `typescript-js`, `ios-swift` | 25 (+169 / -125) | 0 | 0 |
| Web + iOS App B | `HEAD~10` | 44.4 ms | `typescript-js`, `ios-swift` | 15 (+918 / -58) | 0 | 0 |
| TypeScript App | `HEAD~3` | 25.3 ms | `typescript-js` | 21 (+1,580 / -36) | 3 | 0 |
| 靜態文件 / 支援網站 | `HEAD~10` | 18.9 ms | none | 33 (+1,002 / -55) | 0 | 0 |
| Python 工具腳本（無 `pyproject.toml`） | `HEAD~10` | 57.7 ms | none | 136 (+5,045 / -189) | 0 | 0 |
| Godot 遊戲專案（含 TS 輔助腳本） | `HEAD~10` | 112.1 ms | none | 214 (+13,425 / -714) | 1 | 1（真實命中）\* |
| macOS Swift App | `HEAD~10` | 109.1 ms | `ios-swift` | 19 (+2,938 / -422) | 1 | 0 |

*\*確認為真實命中：一段跨行的純註解 `catch` 區塊（`// A failed acquisition has no lock to release.`），這類刻意忽略的錯誤正好適合用 `reviewgate:allow err/swallowed -- <reason>` 明確標註原因。*

- **自我檢查修掉的誤報**：最初用 `reviewgate` 掃描自己的初始程式碼時，`crates/core/src/shortcuts.rs` 裡的規則字串出現 6 筆誤報（例如 `t.contains("#[ignore")`）。把過濾從行級改成 `tree-sitter` 區間遮罩後，誤報降為 **0**。
- **Binary 大小**：本機 release binary 為 `27 MB`（靜態連結 5 套 `tree-sitter` C grammar）；GitHub Release 壓縮封裝後各平台約 `3.05 ~ 3.15 MB`。

## 使用場景

- **快速篩檢 AI 產生的 PR**：先看置頂的高風險檔案、`out-of-scope` 修改與 shortcut 命中，不必從第一張截圖或第一個格式檔慢慢翻。
- **限制雙模型交叉審查範圍**：提供 Claude Code × Codex 共用的 `IN_SCOPE` 清單、diff hash 去重與輪數上限，減少重複挑刺和失控重構。
- **提前發現被弱化的測試**：在相信綠燈之前，先攔下新增的 `.skip`、`#[ignore]`、`XCTSkip` 以及 assertion 數量下降。
- **搭配突變測試確認測試保護力**：透過 `reviewgate adapters` 取得對應語言的 diff 突變測試指令（`xcmutate`、`Mutflow`/`PITest`、`Stryker`、`mutmut`、`cargo mutants --in-diff`）。
- **接進 CI 留言 PR 摘要**：將 `--format markdown` 直接輸出到 PR 留言或 GitHub Actions Step Summary，附上紅黃綠 Mermaid 風險圖。

## Demo：實際抓得到問題的驗證集

只有「pass」不代表真的有在檢查。repo 內附 [`./demo/run.sh`](demo/run.sh)（CI 也會自動執行），會在暫存 git repo 內比較跨 **Swift、Kotlin、TypeScript、Python、Rust** 的 `before/` 與 `after/`，同時驗證真實違規與誤報防護（字串內的 `#[ignore]` / `todo!()`、有實際處理錯誤的 `catch`，以及附理由的 `reviewgate:allow`）：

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

其中 `tests/BillingTests.swift` 的整檔 assertion 總數維持 `3 -> 3`，但工具仍精準抓出 `testRefund: assertions 2 -> 1`。完整說明見 [`demo/README.md`](demo/README.md)。

## 使用方式

### 安裝

可以直接到 [GitHub Releases (`v0.1.0`)](https://github.com/CypressKuo/reviewgate/releases/tag/v0.1.0) 下載 Linux（x86_64）、macOS（arm64 / x86_64）或 Windows（x86_64）的預編譯封裝（附 `.sha256` 校驗檔），或是從原始碼編譯：

```bash
cargo install --path crates/cli
```

### 常用指令

```bash
# 在 repo 根目錄產生預設的 reviewgate.toml
reviewgate init

# 檢查目前未提交的變更（預設 terminal 格式）
reviewgate check

# 指定本次任務範圍，輸出精簡格式給 AI agent（遇違規時 exit 1）
reviewgate check --base origin/main --scope "ios/App/Profile/**" --format agent --strict

# 產生可直接貼上 PR 的 Markdown 摘要與 Mermaid 風險圖
reviewgate check --base origin/main --format markdown

# 只檢查 staged 變更，不寫入 .reviewgate/state.json
reviewgate check --staged --dry-run

# 展開所有低風險與媒體素材檔
reviewgate check --base origin/main --all

# 偵測子專案生態系並印出建議的突變測試指令
reviewgate adapters --base origin/main

# 進入各子專案目錄實際執行偵測到的 lint 檢查
reviewgate check --base origin/main --run-checks

# 開始新任務或新 PR 時重設 diff hash 與輪數計數器
reviewgate reset
```

### `agent` 格式輸出範例

（路徑已去識別化，取自真實執行結果）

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

在 `.github/workflows/reviewgate.yml` 加入以下設定，就能在每個 PR 自動更新同一則 `reviewgate` 摘要留言（含 Mermaid 風險圖）：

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

| Code | Verdict | 意義 |
|---:|---|---|
| `0` | `skip` / `proceed` | 空 diff 或 hash 未變（略過），或是可以進入有上限的交叉審查 |
| `1` | `blocked` | 在 `--strict` 或設定啟用下發現範圍外修改 / shortcut，或 adapter lint 失敗 |
| `2` | `human_handoff` | 超過 `max_rounds`，停止自動迴圈並交回人工決定 |
| `3` | error | 設定檔、git 或 I/O 錯誤 |

### 設定檔（`reviewgate.toml`）

執行 `reviewgate init` 或複製 [`reviewgate.example.toml`](reviewgate.example.toml) 即可調整：

- `max_rounds`（預設 `2`）
- `fail_on_out_of_scope` / `fail_on_shortcuts`（預設 `false`，可用 `--strict` 臨時開啟）
- `[scope]`：`include`、`adjacent` globs
- `[risk]`：額外的 `high` / `low` globs（會與內建預設合併）
- `[shortcuts]`：`enabled`、`ignore_rules`、`ignore_paths`
- `[adapters]`：個別開關 `ios`、`android`、`typescript`、`python`、`rust`

### 偵測的生態系與建議工具

| 生態系 | 偵測檔案（深度 ≤ 2） | 建議的 diff 突變測試工具 |
|---|---|---|
| iOS (Swift) | `Package.swift`、`*.xcworkspace`、`*.xcodeproj` | `xcmutate --since <base>` |
| Android (Kotlin) | `settings.gradle.kts`、`build.gradle.kts`、`build.gradle` | `Mutflow`（K2 plugin）或 `PITest` |
| TypeScript / JS | `package.json` | `npx stryker run --incremental` |
| Python | `pyproject.toml`、`setup.py` | `mutmut run` |
| Rust | `Cargo.toml` | `cargo mutants --in-diff <(git diff <base>)` |

## Agent Skill（`SKILL.md`）

repo 內附一份符合開放標準的 [`skills/reviewgate/SKILL.md`](skills/reviewgate/SKILL.md)，把交叉審查流程直接綁定 `reviewgate` 的 verdict 與 exit code，可共用在 Claude Code、Codex、Cursor、Gemini CLI 與 Antigravity：

```bash
# Claude Code
ln -s "$(pwd)/skills/reviewgate" ~/.claude/skills/reviewgate

# Antigravity / Gemini config
ln -s "$(pwd)/skills/reviewgate" ~/.gemini/config/skills/reviewgate
```

使用提醒：

- **事件觸發，不做背景輪詢**：`reviewgate` 不會在背景定時重跑，也不會陷入無限迴圈。直接輸入 `/reviewgate`（建議順便指定 `--scope` 與 `--base`，換新任務前記得跑 `reviewgate reset`），或掛到 git `pre-commit` hook、agent 的 Stop hook 與 CI 上。
- **第二模型需明確指定**：`SKILL.md` 沒有綁死特定的第二模型 CLI。如果要做雙模型交叉審查（例如 Claude Code × Codex），提示時多說一句請 agent 呼叫第二個模型，它就會只把 `IN_SCOPE` diff 和 `reviewgate` 輸出丟過去。

## 限制與取捨

- **`git diff` 加上 `--no-renames`**：為了在數百個二進位素材檔的 repo 上把 git 耗時壓低約 5.5 倍，改名檔案會顯示為刪除加新增，不影響 canonical diff hash 與規則檢查。
- **函式層級的 assertion 比對**：`test/assertion-removed` 會優先按測試函式名稱比對修改前後的 assertion 數量（遇到刪除整個測試函式或頂層 assertion 時退回檔案總數）。把 assertion 抽進共用 helper 時仍可能觸發警告，這時可用 `reviewgate:allow test/assertion-removed -- <reason>` 記錄原因。
- **Adapter 偵測深度**：往下掃描最多 2 層子目錄，每個生態系取第一個命中的主要設定檔。
- **不能取代測試或覆蓋率工具**：`reviewgate` 只負責審查前的快速把關；行為正確性仍要搭配測試套件與 diff 突變測試確認。

## 專案架構

```text
reviewgate/
├── Cargo.toml                  # Workspace 設定、共用 lints、release LTO/strip profile
├── .github/workflows/          # CI（fmt/test/clippy/PR self-check）與 4 平台 Release workflow
├── crates/
│   ├── core/                   # 純 library（不依賴 CLI）
│   │   └── src/
│   │       ├── adapters.rs     # Monorepo 生態系偵測與 lint 執行器
│   │       ├── ast.rs          # tree-sitter 區間遮罩、跨行 catch、assertion 數量比對
│   │       ├── config.rs       # TOML 設定載入與驗證
│   │       ├── diff.rs         # git diff -U0 解析、canonical SHA-256 hash、git show
│   │       ├── engine.rs       # 閘門流程編排與 verdict 判定
│   │       ├── report.rs       # GateReport、Verdict 與 exit codes
│   │       ├── shortcuts.rs    # diff 規則掃描與需附理由的 allow 註解解析
│   │       ├── state.rs        # 原子寫入的 .reviewgate/state.json 狀態管理
│   │       └── triage.rs       # 範圍三分類與風險分級
│   └── cli/                    # 薄層 clap CLI（terminal、markdown、json、agent 輸出）
└── skills/reviewgate/          # 可攜式 SKILL.md
```

## 開發與測試

```bash
cargo fmt --all -- --check
cargo test --workspace --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
```
