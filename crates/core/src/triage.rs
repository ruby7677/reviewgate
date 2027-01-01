use crate::config::{RiskConfig, ScopeConfig};
use crate::diff::{FileDiff, FileStatus};
use globset::{Glob, GlobSet, GlobSetBuilder};
use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum TriageError {
    #[error("invalid glob pattern '{pattern}': {source}")]
    InvalidGlob {
        pattern: String,
        source: globset::Error,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    InScope,
    Adjacent,
    OutOfScope,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Risk {
    Low,
    Medium,
    High,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TriagedFile {
    pub path: String,
    pub status: FileStatus,
    pub added_count: usize,
    pub removed_count: usize,
    pub scope: Scope,
    pub risk: Risk,
    pub reasons: Vec<String>,
}

const DEFAULT_HIGH_RISK_GLOBS: &[&str] = &[
    "**/*auth*",
    "**/*payment*",
    "**/*billing*",
    "**/*checkout*",
    "**/*order*",
    "**/*security*",
    "**/*migration*",
    "**/*migrations/**",
    "**/*schema*",
    "**/Info.plist",
    "**/*.entitlements",
    "**/*.pbxproj",
    "**/AndroidManifest.xml",
    "**/build.gradle",
    "**/build.gradle.kts",
    "**/Podfile.lock",
    "**/Package.resolved",
    "**/package-lock.json",
    "**/pnpm-lock.yaml",
    "**/yarn.lock",
    "**/Cargo.lock",
    "**/uv.lock",
    "**/poetry.lock",
    "**/composer.lock",
    ".github/workflows/**",
    "**/.env*",
];

const DEFAULT_LOW_RISK_GLOBS: &[&str] = &[
    "**/*.md",
    "**/*.png",
    "**/*.jpg",
    "**/*.jpeg",
    "**/*.webp",
    "**/*.gif",
    "**/*.svg",
    "**/*.mp4",
    "**/*.mov",
    "**/*.pdf",
    "docs/**",
    "tests/**",
    "**/__tests__/**",
    "**/*Tests/**",
    "**/*Test.swift",
    "**/*Tests.swift",
    "**/*Test.kt",
    "**/*Tests.kt",
    "**/*.test.*",
    "**/*.spec.*",
    "**/test_*.py",
    "**/*_test.py",
    "**/*_test.rs",
];

fn build_globset<'a>(patterns: impl IntoIterator<Item = &'a str>) -> Result<GlobSet, TriageError> {
    let mut builder = GlobSetBuilder::new();
    for pattern in patterns {
        let glob = Glob::new(pattern).map_err(|source| TriageError::InvalidGlob {
            pattern: pattern.to_string(),
            source,
        })?;
        builder.add(glob);
    }
    builder.build().map_err(|source| TriageError::InvalidGlob {
        pattern: "<combined>".to_string(),
        source,
    })
}

pub fn triage_files(
    files: &[FileDiff],
    scope_cfg: &ScopeConfig,
    risk_cfg: &RiskConfig,
) -> Result<Vec<TriagedFile>, TriageError> {
    let has_scope = !scope_cfg.include.is_empty();
    let include_set = build_globset(scope_cfg.include.iter().map(String::as_str))?;
    let adjacent_set = build_globset(scope_cfg.adjacent.iter().map(String::as_str))?;

    let high_set = build_globset(
        DEFAULT_HIGH_RISK_GLOBS
            .iter()
            .copied()
            .chain(risk_cfg.high.iter().map(String::as_str)),
    )?;
    let low_set = build_globset(
        DEFAULT_LOW_RISK_GLOBS
            .iter()
            .copied()
            .chain(risk_cfg.low.iter().map(String::as_str)),
    )?;

    let mut out = Vec::with_capacity(files.len());
    for file in files {
        let path = file.path.as_str();
        let lower_path = path.to_ascii_lowercase();
        let mut reasons = Vec::new();

        let scope = if !has_scope || include_set.is_match(path) {
            Scope::InScope
        } else if adjacent_set.is_match(path) {
            reasons.push("matches adjacent scope pattern".to_string());
            Scope::Adjacent
        } else {
            reasons.push("outside declared scope".to_string());
            Scope::OutOfScope
        };

        let risk = if high_set.is_match(path) || high_set.is_match(&lower_path) {
            reasons.push("sensitive or config path".to_string());
            Risk::High
        } else if low_set.is_match(path) {
            Risk::Low
        } else {
            Risk::Medium
        };

        out.push(TriagedFile {
            path: file.path.clone(),
            status: file.status,
            added_count: file.added_count,
            removed_count: file.removed_count,
            scope,
            risk,
            reasons,
        });
    }

    // Sort highest risk and most urgent scope first for fast human triage.
    out.sort_by(|a, b| {
        b.risk
            .cmp(&a.risk)
            .then_with(|| b.scope.cmp(&a.scope))
            .then_with(|| a.path.cmp(&b.path))
    });

    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diff::FileDiff;

    fn file(path: &str) -> FileDiff {
        FileDiff {
            path: path.to_string(),
            old_path: None,
            status: FileStatus::Modified,
            added_count: 5,
            removed_count: 1,
            added_lines: Vec::new(),
        }
    }

    #[test]
    fn classifies_scope_and_mobile_high_risk_paths() -> Result<(), TriageError> {
        let files = vec![
            file("ios/App/ProfileView.swift"),
            file("ios/App/Info.plist"),
            file("ios/AppTests/ProfileViewTests.swift"),
            file("android/app/src/main/BillingClient.kt"),
        ];
        let scope_cfg = ScopeConfig {
            include: vec!["ios/App/ProfileView.swift".to_string()],
            adjacent: vec!["ios/AppTests/**".to_string()],
        };
        let triaged = triage_files(&files, &scope_cfg, &RiskConfig::default())?;

        let by_path = |p: &str| {
            triaged
                .iter()
                .find(|t| t.path == p)
                .map(|t| (t.scope, t.risk))
        };
        assert_eq!(
            by_path("ios/App/ProfileView.swift"),
            Some((Scope::InScope, Risk::Medium))
        );
        assert_eq!(
            by_path("ios/App/Info.plist"),
            Some((Scope::OutOfScope, Risk::High))
        );
        assert_eq!(
            by_path("ios/AppTests/ProfileViewTests.swift"),
            Some((Scope::Adjacent, Risk::Low))
        );
        assert_eq!(
            by_path("android/app/src/main/BillingClient.kt"),
            Some((Scope::OutOfScope, Risk::High))
        );
        Ok(())
    }

    #[test]
    fn classifies_flat_php_project_paths() -> Result<(), TriageError> {
        let cases = [
            (".env", Scope::OutOfScope, Risk::High),
            ("api/config/.env.example", Scope::InScope, Risk::High),
            ("composer.lock", Scope::OutOfScope, Risk::High),
            ("order_query.php", Scope::OutOfScope, Risk::High),
            ("api/OrderService.php", Scope::InScope, Risk::High),
            ("api/payment.php", Scope::InScope, Risk::High),
            ("checkout.php", Scope::OutOfScope, Risk::High),
            ("api/store_sync.php", Scope::InScope, Risk::Medium),
            ("index.php", Scope::OutOfScope, Risk::Medium),
            ("composer.json", Scope::OutOfScope, Risk::Medium),
            ("tests/run.php", Scope::Adjacent, Risk::Low),
            // Sensitive names win over the low-risk `tests/**` pattern.
            ("tests/catalog-order-test.php", Scope::Adjacent, Risk::High),
        ];
        let files: Vec<FileDiff> = cases.iter().map(|(path, _, _)| file(path)).collect();
        let scope_cfg = ScopeConfig {
            include: vec!["api/**".to_string()],
            adjacent: vec!["tests/**".to_string()],
        };
        let triaged = triage_files(&files, &scope_cfg, &RiskConfig::default())?;
        for (path, scope, risk) in cases {
            let actual = triaged
                .iter()
                .find(|t| t.path == path)
                .map(|t| (t.scope, t.risk));
            assert_eq!(actual, Some((scope, risk)), "{path}");
        }
        Ok(())
    }
}
