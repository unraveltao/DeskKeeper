use crate::types::{EvidenceLevel, EvidenceSource};
use clap::{Parser, Subcommand};
use std::path::PathBuf;

#[derive(Parser, Debug)]
#[command(
    name = "dk",
    version,
    about = "DeskKeeper v0.1 - Windows asset ledger and safe, authorized migration CLI",
    long_about = "DeskKeeper (dk) manages a local SQLite asset ledger, read-only compatible imports of existing management ledgers, evidence levels, and plan-then-apply migrations.\nMove only creates plans; apply requires --plan and --confirm <same plan_id>.\nAll write paths refuse overwrite, protected paths, out-of-scope paths, and reparse points."
)]
pub struct Cli {
    /// Explicit SQLite database path (overrides --data-dir, DK_DB, default)
    #[arg(long, global = true, value_name = "PATH")]
    pub db: Option<PathBuf>,

    /// DeskKeeper data directory (contains deskkeeper.sqlite3, config.toml, plans/)
    #[arg(long, global = true, value_name = "DIR")]
    pub data_dir: Option<PathBuf>,

    /// Emit structured JSON envelope on stdout (both success and errors)
    #[arg(long, global = true)]
    pub json: bool,

    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Subcommand, Debug)]
pub enum Commands {
    /// Initialize database, schema migrations, config.toml and built-in protection rules
    Init {
        /// Authorized scope root for moves (repeatable)
        #[arg(long = "scope")]
        scope: Vec<String>,
    },

    /// Register a new asset (idempotent by external ID + volume or path + volume)
    Add {
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        path: Option<String>,
        #[arg(long = "external-id")]
        external_id: Option<String>,
        #[arg(long = "type", default_value = "other")]
        asset_type: String,
        #[arg(long, default_value = "managed")]
        status: String,
        #[arg(long)]
        scope: Option<String>,
        #[arg(long)]
        risk: Option<String>,
        #[arg(long = "evidence-level")]
        evidence_level: Option<EvidenceLevel>,
        #[arg(long = "evidence-source")]
        evidence_source: Option<EvidenceSource>,
        #[arg(long)]
        note: Option<String>,
        #[arg(long = "update-existing")]
        update_existing: bool,
    },

    /// List assets with filters
    List {
        #[arg(long)]
        status: Option<String>,
        #[arg(long = "type")]
        asset_type: Option<String>,
        #[arg(long, default_value_t = 500)]
        limit: usize,
        #[arg(long, default_value_t = 0)]
        offset: usize,
        #[arg(long = "include-archived")]
        include_archived: bool,
    },

    /// Find assets by name, ID, external ID, or path (current or historical)
    Find {
        query: String,
        #[arg(long)]
        status: Option<String>,
        #[arg(long = "type")]
        asset_type: Option<String>,
    },

    /// Show full asset details (locations, evidence, history, plans) or a plan
    Info {
        ident: Option<String>,
        #[arg(long = "plan")]
        plan: Option<String>,
    },

    /// Show chronological operation/audit history for an asset or plan
    History {
        ident: Option<String>,
        #[arg(long = "plan")]
        plan: Option<String>,
        /// List recent migration plans
        #[arg(long = "plans")]
        list_plans: bool,
        #[arg(long, default_value_t = 200)]
        limit: usize,
    },

    /// Read-only compatible import of registry.json and/or policy.yaml (never writes source)
    Import {
        /// Path to registry.json (schema 1.0)
        #[arg(long = "registry")]
        registry: Option<String>,
        /// Path to policy.yaml (imports protected_paths and system_managed_roots)
        #[arg(long = "policy")]
        policy: Option<String>,
        /// Update mutable fields on existing deduplicated assets
        #[arg(long = "update-existing")]
        update_existing: bool,
    },

    /// Scan a directory non-recursively (or bounded depth) without following reparse points
    Scan {
        #[arg(long)]
        root: String,
        #[arg(long, default_value_t = 1)]
        depth: usize,
        /// Compute SHA-256 for top-level files
        #[arg(long)]
        hash: bool,
        #[arg(long = "type", default_value = "app")]
        asset_type: String,
        /// Also import protected rules from policy.yaml first
        #[arg(long = "policy")]
        policy: Option<String>,
    },

    /// Read-only audit of asset paths, duplicates, evidence gaps and interrupted plans
    Audit {
        #[arg(long = "scope")]
        scope: Vec<String>,
        /// Exit with code 13 when high or medium findings exist
        #[arg(long)]
        strict: bool,
        /// Import protected rules from policy.yaml before auditing
        #[arg(long = "policy")]
        policy: Option<String>,
    },

    /// Record an external tool/AI operation and its evidence level (never executes it)
    Record {
        /// Asset ID or external ID
        #[arg(long = "asset")]
        asset: String,
        /// External action label (install, uninstall, migrate_external, launch, restore, note, ...)
        #[arg(long)]
        action: String,
        /// Reported result: success, failure, partial, unknown
        #[arg(long, default_value = "unknown")]
        result: String,
        /// Claimed evidence level (defaults to ai_report)
        #[arg(long = "evidence-level")]
        evidence_level: Option<EvidenceLevel>,
        /// Who reported the evidence (external, ai, dk)
        #[arg(long = "evidence-source", default_value = "external")]
        evidence_source: EvidenceSource,
        /// New path if an external tool moved the asset (asset ID stays unchanged)
        #[arg(long = "new-path")]
        new_path: Option<String>,
        /// Update asset status label
        #[arg(long)]
        status: Option<String>,
        #[arg(long)]
        note: Option<String>,
        #[arg(long = "external-ref")]
        external_ref: Option<String>,
    },

    /// Export ledger in JSON, registry-json (compatible schema 1.0), or CSV
    Export {
        #[arg(long, default_value = "json")]
        format: String,
        #[arg(long)]
        out: Option<String>,
        #[arg(long)]
        status: Option<String>,
    },

    /// Create a migration plan ONLY (never modifies source or target on disk)
    Move {
        /// Asset ID or external ID
        asset: String,
        /// Exact destination path for the asset (must not already exist)
        #[arg(long)]
        to: Option<String>,
        /// Existing or creatable parent directory; target = <dir>/<source_name> (must not exist)
        #[arg(long = "to-dir")]
        to_dir: Option<String>,
        /// Authorized scope root(s) required to contain both source and target
        #[arg(long = "scope")]
        scope: Vec<String>,
        /// Custom directory where reversible source backup is placed
        #[arg(long = "backup-root")]
        backup_root: Option<String>,
    },

    /// Execute an explicitly authorized plan (copy -> verify -> place -> reversible backup)
    Apply {
        #[arg(long)]
        plan: String,
        /// Must exactly equal the plan ID (binding only; not a substitute for authorization)
        #[arg(long)]
        confirm: String,
        /// Explicit user authorization reference (e.g. user task/turn ID); required non-empty
        #[arg(long = "authorize")]
        authorize: Option<String>,
        #[arg(long = "approval-note")]
        approval_note: Option<String>,
        /// Optional plan JSON file whose plan_id must match
        #[arg(long = "plan-file")]
        plan_file: Option<String>,
    },

    /// Verify migration target (or asset path) integrity against SHA-256 baseline
    Verify {
        #[arg(long)]
        plan: Option<String>,
        #[arg(long)]
        asset: Option<String>,
        /// Explicitly remove the reversible backup (never automatic; requires --confirm and --authorize)
        #[arg(long)]
        finalize: bool,
        #[arg(long)]
        confirm: Option<String>,
        /// Explicit user authorization reference required for --finalize
        #[arg(long = "authorize")]
        authorize: Option<String>,
    },

    /// Restore an applied/verified/interrupted migration back to its original source path
    Recover {
        #[arg(long)]
        plan: String,
        /// Must exactly equal the plan ID
        #[arg(long)]
        confirm: String,
        /// Explicit user authorization reference (non-empty); never a substitute for safety checks
        #[arg(long = "authorize")]
        authorize: Option<String>,
    },
}
