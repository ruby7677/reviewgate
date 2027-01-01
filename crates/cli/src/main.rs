mod render;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand, ValueEnum};
use reviewgate_core::adapters::detect_adapters;
use reviewgate_core::config::{Config, DEFAULT_CONFIG_FILENAME};
use reviewgate_core::state::GateState;
use reviewgate_core::{EvaluateOptions, evaluate};
use std::path::PathBuf;
use std::process::ExitCode;

#[derive(Parser)]
#[command(
    name = "reviewgate",
    version,
    about = "Anti-divergence review gate CLI for AI coding agents across iOS, Android, TS/JS, Python, Rust, and PHP"
)]
struct Cli {
    /// Repository root directory
    #[arg(long, default_value = ".", global = true)]
    repo: PathBuf,

    /// Optional path to reviewgate.toml
    #[arg(long, global = true)]
    config: Option<PathBuf>,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Evaluate the current diff against hash-dedup, round-cap, scope triage, and shortcut rules
    Check {
        /// Git base ref to diff against (e.g. origin/main, HEAD)
        #[arg(long)]
        base: Option<String>,

        /// Inspect staged changes (`git diff --cached`)
        #[arg(long)]
        staged: bool,

        /// Read unified diff from a file instead of invoking git
        #[arg(long)]
        diff_file: Option<PathBuf>,

        /// Override allowed in-scope glob pattern(s) for this task
        #[arg(long = "scope")]
        scopes: Vec<String>,

        /// Output format
        #[arg(long, value_enum, default_value_t = OutputFormat::Terminal)]
        format: OutputFormat,

        /// Force review even if the diff hash is unchanged
        #[arg(long)]
        force: bool,

        /// Do not update `.reviewgate/state.json`
        #[arg(long)]
        dry_run: bool,

        /// Run auto-detected ecosystem lint checks and include results
        #[arg(long)]
        run_checks: bool,

        /// Fail (exit 1) on out-of-scope changes or shortcut findings
        #[arg(long)]
        strict: bool,

        /// Show all low-risk and media/asset files in terminal output
        #[arg(long)]
        all: bool,
    },

    /// Create a starter reviewgate.toml in the repository root
    Init {
        /// Overwrite existing reviewgate.toml
        #[arg(long)]
        force: bool,
    },

    /// Reset stored diff hash and round counter (`.reviewgate/state.json`)
    Reset,

    /// Show detected ecosystems and recommended lint/test/mutation commands
    Adapters {
        /// Git base ref used inside suggested mutation commands
        #[arg(long, default_value = "origin/main")]
        base: String,

        /// Emit JSON output
        #[arg(long)]
        json: bool,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum OutputFormat {
    Terminal,
    Markdown,
    Json,
    Agent,
}

fn main() -> ExitCode {
    match run() {
        Ok(code) => ExitCode::from(code),
        Err(err) => {
            eprintln!("error: {err:#}");
            ExitCode::from(3)
        }
    }
}

fn run() -> Result<u8> {
    let cli = Cli::parse();

    match cli.command {
        Commands::Check {
            base,
            staged,
            diff_file,
            scopes,
            format,
            force,
            dry_run,
            run_checks,
            strict,
            all,
        } => {
            let config = Config::load(&cli.repo, cli.config.as_deref())?;
            let report = evaluate(
                &cli.repo,
                &config,
                &EvaluateOptions {
                    base,
                    staged,
                    diff_file,
                    scope_override: scopes,
                    force,
                    dry_run,
                    run_checks,
                    strict,
                },
            )?;

            let output = match format {
                OutputFormat::Terminal => render::render_terminal(&report, all),
                OutputFormat::Markdown => render::render_markdown(&report),
                OutputFormat::Agent => render::render_agent(&report),
                OutputFormat::Json => {
                    format!("{}\n", serde_json::to_string_pretty(&report)?)
                }
            };
            print!("{output}");

            Ok(report.verdict.exit_code() as u8)
        }
        Commands::Init { force } => {
            let target = cli.repo.join(DEFAULT_CONFIG_FILENAME);
            if target.exists() && !force {
                anyhow::bail!(
                    "{} already exists (use --force to overwrite)",
                    target.display()
                );
            }
            let template = include_str!("../../../reviewgate.example.toml");
            std::fs::write(&target, template)
                .with_context(|| format!("failed to write {}", target.display()))?;
            println!("Created {}", target.display());
            Ok(0)
        }
        Commands::Reset => {
            let removed = GateState::reset(&cli.repo)?;
            if removed {
                println!("Reset reviewgate state.");
            } else {
                println!("No reviewgate state found.");
            }
            Ok(0)
        }
        Commands::Adapters { base, json } => {
            let config = Config::load(&cli.repo, cli.config.as_deref())?;
            let adapters = detect_adapters(&cli.repo, &config.adapters, &base);
            if json {
                println!("{}", serde_json::to_string_pretty(&adapters)?);
            } else {
                print!("{}", render::render_adapters(&adapters));
            }
            Ok(0)
        }
    }
}
