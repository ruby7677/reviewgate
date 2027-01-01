pub mod adapters;
pub mod ast;
pub mod config;
pub mod diff;
pub mod engine;
mod php;
pub mod report;
pub mod shortcuts;
pub mod state;
pub mod triage;

pub use config::Config;
pub use diff::{AddedLine, DiffSummary, FileDiff, FileStatus};
pub use engine::{EvaluateOptions, GateError, evaluate};
pub use report::{CheckResult, DegradedFile, GateReport, Verdict};
pub use shortcuts::{Finding, Severity};
pub use state::{GateState, RoundRecord};
pub use triage::{Risk, Scope, TriagedFile};
