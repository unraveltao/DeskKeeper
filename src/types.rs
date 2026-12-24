use clap::ValueEnum;
use serde::{Deserialize, Serialize};
use std::fmt;

/// Evidence hierarchy: higher rank = stronger proof. DK also records *who* produced
/// the evidence (evidence_source: dk vs external vs ai) so an external claim of
/// app launch is never confused with DK-observed file checksums.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "snake_case")]
#[value(rename_all = "snake_case")]
pub enum EvidenceLevel {
    /// AI 报告或外部文字声明，DK 未独立核验
    #[value(alias = "ai-report")]
    AiReport,
    /// DK 实测路径存在及元数据
    #[value(alias = "path-observed")]
    PathObserved,
    /// 文件内容哈希校验一致（SHA-256）
    #[value(alias = "checksum-verified", alias = "file_verified")]
    ChecksumVerified,
    /// 实际恢复/回退经过测试且内容一致
    #[value(alias = "restore-tested")]
    RestoreTested,
    /// 应用实际启动验证通过
    #[value(alias = "app-launch-verified", alias = "app_launch")]
    AppLaunchVerified,
}

impl EvidenceLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AiReport => "ai_report",
            Self::PathObserved => "path_observed",
            Self::ChecksumVerified => "checksum_verified",
            Self::RestoreTested => "restore_tested",
            Self::AppLaunchVerified => "app_launch_verified",
        }
    }
}

impl fmt::Display for EvidenceLevel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for EvidenceLevel {
    type Err = String;
    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "ai_report" => Ok(Self::AiReport),
            "path_observed" => Ok(Self::PathObserved),
            "checksum_verified" | "file_verified" => Ok(Self::ChecksumVerified),
            "restore_tested" => Ok(Self::RestoreTested),
            "app_launch_verified" | "app_launch" => Ok(Self::AppLaunchVerified),
            other => Err(format!("unknown evidence level: {other}")),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "snake_case")]
#[value(rename_all = "snake_case")]
pub enum EvidenceSource {
    /// Produced by DeskKeeper's own measurements
    Dk,
    /// Reported by an external tool or script
    External,
    /// Reported by an AI agent without direct tool measurement
    Ai,
}

impl EvidenceSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Dk => "dk",
            Self::External => "external",
            Self::Ai => "ai",
        }
    }
}

impl fmt::Display for EvidenceSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Statuses compatible with E:\00_Management\registry.json asset_statuses plus
/// additional DeskKeeper statuses (e.g. installed/uninstalled lifecycle markers).
pub const KNOWN_STATUSES: &[&str] = &[
    "managed",
    "legacy",
    "protected",
    "pending_review",
    "migrated",
    "archived",
    "deleted",
    "recycled_observed",
    "installed",
    "uninstalled",
    "unverified",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocationRecord {
    pub id: i64,
    pub asset_id: String,
    pub path: String,
    pub volume_serial: Option<u32>,
    pub volume_root: Option<String>,
    pub kind: String,
    pub is_current: bool,
    pub observed: bool,
    pub evidence_level: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AssetRecord {
    pub id: String,
    pub external_id: Option<String>,
    pub name: String,
    pub asset_type: String,
    pub status: String,
    pub scope: Option<String>,
    pub risk: Option<String>,
    pub dedup_key: String,
    pub source: String,
    pub source_ref: Option<String>,
    pub source_sha256: Option<String>,
    pub legacy_evidence: Option<String>,
    pub evidence_level: String,
    pub evidence_source: String,
    pub notes: Option<String>,
    pub extra_json: serde_json::Value,
    pub created_at: String,
    pub updated_at: String,
    pub current_path: Option<String>,
    pub volume_serial: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OperationRecord {
    pub id: i64,
    pub operation_id: String,
    pub asset_id: Option<String>,
    pub plan_id: Option<String>,
    pub kind: String,
    pub status: String,
    pub action: Option<String>,
    pub evidence_level: Option<String>,
    pub evidence_source: String,
    pub path_before: Option<String>,
    pub path_after: Option<String>,
    pub details: serde_json::Value,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PolicyRule {
    pub path: String,
    pub rule_type: String,
    pub mode: Option<String>,
    pub risk: Option<String>,
    pub reason: Option<String>,
    pub recursive: bool,
    pub source: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlanSummary {
    pub plan_id: String,
    pub asset_id: String,
    pub source_path: String,
    pub target_path: String,
    pub status: String,
    pub cross_volume: bool,
    pub backup_path: Option<String>,
    pub staging_path: Option<String>,
    pub last_error: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}
