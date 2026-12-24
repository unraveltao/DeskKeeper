use crate::error::{exit, DkError, Result};
use crate::paths::{display_path, normalize_abs, path_key_str, volume_root_str, volume_serial_of};
use crate::types::{AssetRecord, LocationRecord, OperationRecord, PlanSummary, PolicyRule};
use chrono::Local;
use rusqlite::{
    params, Connection, OpenFlags, OptionalExtension, Row, Transaction, TransactionBehavior,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;
use uuid::Uuid;

pub const SCHEMA_VERSION: i32 = 1;
pub const DB_FILENAME: &str = "deskkeeper.sqlite3";
pub const CONFIG_FILENAME: &str = "config.toml";

pub fn now_rfc3339() -> String {
    Local::now().to_rfc3339()
}

pub fn new_id(prefix: &str) -> String {
    let short = Uuid::new_v4().simple().to_string();
    format!("{prefix}-{}", &short[..16])
}

pub fn new_uuid() -> String {
    Uuid::new_v4().to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    pub version: u32,
    pub allowed_roots: Vec<String>,
    pub built_in_protection: bool,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            version: 1,
            allowed_roots: Vec::new(),
            built_in_protection: true,
        }
    }
}

#[derive(Debug, Clone)]
pub struct DbPaths {
    pub data_dir: PathBuf,
    pub db_path: PathBuf,
    pub config_path: PathBuf,
    pub plan_dir: PathBuf,
}

pub fn resolve_paths(db_flag: Option<&Path>, data_dir_flag: Option<&Path>) -> Result<DbPaths> {
    if let Some(db) = db_flag {
        let db_abs = normalize_abs(db)?;
        let data_dir = db_abs
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        return Ok(DbPaths {
            config_path: data_dir.join(CONFIG_FILENAME),
            plan_dir: data_dir.join("plans"),
            data_dir,
            db_path: db_abs,
        });
    }
    if let Ok(env_db) = std::env::var("DK_DB") {
        if !env_db.trim().is_empty() {
            return resolve_paths(Some(Path::new(&env_db)), None);
        }
    }
    let data_dir = if let Some(dd) = data_dir_flag {
        normalize_abs(dd)?
    } else if let Ok(env_dd) = std::env::var("DK_DATA_DIR") {
        if env_dd.trim().is_empty() {
            default_data_dir()
        } else {
            normalize_abs(Path::new(&env_dd))?
        }
    } else {
        default_data_dir()
    };
    Ok(DbPaths {
        config_path: data_dir.join(CONFIG_FILENAME),
        plan_dir: data_dir.join("plans"),
        db_path: data_dir.join(DB_FILENAME),
        data_dir,
    })
}

fn default_data_dir() -> PathBuf {
    if let Ok(la) = std::env::var("LOCALAPPDATA") {
        PathBuf::from(la).join("DeskKeeper")
    } else if let Ok(up) = std::env::var("USERPROFILE") {
        PathBuf::from(up).join(".deskkeeper")
    } else {
        PathBuf::from(".").join(".deskkeeper")
    }
}

pub fn load_config(data_dir: &Path) -> Result<AppConfig> {
    let cfg_path = data_dir.join(CONFIG_FILENAME);
    if !cfg_path.exists() {
        return Ok(AppConfig::default());
    }
    let text = fs::read_to_string(&cfg_path)
        .map_err(|e| DkError::internal(format!("Cannot read {}: {e}", cfg_path.display())))?;
    toml::from_str::<AppConfig>(&text).map_err(|e| {
        DkError::format(
            format!("Invalid config.toml: {e}"),
            json!({ "path": cfg_path }),
        )
    })
}

pub fn save_config(data_dir: &Path, cfg: &AppConfig) -> Result<()> {
    fs::create_dir_all(data_dir)?;
    let text = toml::to_string_pretty(cfg)
        .map_err(|e| DkError::internal(format!("Serialize config failed: {e}")))?;
    fs::write(data_dir.join(CONFIG_FILENAME), text)?;
    Ok(())
}

pub fn open_connection(db_path: &Path, must_exist: bool) -> Result<Connection> {
    if must_exist && !db_path.exists() {
        return Err(DkError::new(
            "not_initialized",
            exit::NOT_INITIALIZED,
            format!(
                "DeskKeeper database does not exist at {}. Run `dk init --db <path>` first.",
                db_path.display()
            ),
            json!({ "db_path": db_path.display().to_string() }),
        ));
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
        | OpenFlags::SQLITE_OPEN_CREATE
        | OpenFlags::SQLITE_OPEN_FULL_MUTEX;
    let conn = Connection::open_with_flags(db_path, flags)?;
    conn.busy_timeout(Duration::from_millis(10000))?;
    if !must_exist {
        // journal_mode is persistent in the database header; set WAL once at init
        // to avoid concurrent connections racing on journal-mode transitions.
        let mode: String = conn.pragma_query_value(None, "journal_mode", |r| r.get(0))?;
        if !mode.eq_ignore_ascii_case("wal") {
            conn.pragma_update(None, "journal_mode", "WAL")?;
        }
    }
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    if must_exist {
        let version: i32 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if version < 1 {
            return Err(DkError::new(
                "not_initialized",
                exit::NOT_INITIALIZED,
                format!(
                    "Database at {} has no DeskKeeper schema (user_version=0). Run `dk init`.",
                    db_path.display()
                ),
                json!({ "db_path": db_path.display().to_string() }),
            ));
        }
    }
    Ok(conn)
}

pub fn open_existing(db_path: &Path) -> Result<Connection> {
    open_connection(db_path, true)
}

pub fn begin_immediate(conn: &Connection) -> Result<Transaction<'_>> {
    let mut last_err = None;
    for attempt in 0..8u32 {
        match Transaction::new_unchecked(conn, TransactionBehavior::Immediate) {
            Ok(tx) => return Ok(tx),
            Err(e) => {
                let dke = DkError::from(e);
                if !dke.is_retryable_contention() || attempt == 7 {
                    return Err(dke);
                }
                last_err = Some(dke);
                std::thread::sleep(Duration::from_millis(15 * (u64::from(attempt) + 1)));
            }
        }
    }
    Err(last_err.unwrap_or_else(|| DkError::internal("BEGIN IMMEDIATE retry exhausted")))
}

/// Run a write transaction as a closure, retrying the whole transaction from scratch
/// (after rollback by dropping Transaction) on transient multi-process WAL contention.
pub fn run_write_tx<T, F>(conn: &mut Connection, mut body: F) -> Result<T>
where
    F: FnMut(&Transaction<'_>) -> Result<T>,
{
    let mut last_err: Option<DkError> = None;
    for attempt in 0..8u32 {
        let tx = begin_immediate(conn)?;
        match body(&tx) {
            Ok(val) => match tx.commit() {
                Ok(()) => return Ok(val),
                Err(e) => {
                    let dke = DkError::from(e);
                    if !dke.is_retryable_contention() || attempt == 7 {
                        return Err(dke);
                    }
                    last_err = Some(dke);
                }
            },
            Err(e) => {
                drop(tx);
                if !e.is_retryable_contention() || attempt == 7 {
                    return Err(e);
                }
                last_err = Some(e);
            }
        }
        std::thread::sleep(Duration::from_millis(15 * (u64::from(attempt) + 1)));
    }
    Err(last_err.unwrap_or_else(|| DkError::internal("write transaction retry exhausted")))
}

pub fn migrate(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        r#"
CREATE TABLE IF NOT EXISTS assets (
    id TEXT PRIMARY KEY,
    external_id TEXT,
    name TEXT NOT NULL,
    asset_type TEXT NOT NULL DEFAULT 'other',
    status TEXT NOT NULL DEFAULT 'managed',
    scope TEXT,
    risk TEXT,
    dedup_key TEXT NOT NULL UNIQUE,
    source TEXT NOT NULL DEFAULT 'manual',
    source_ref TEXT,
    source_sha256 TEXT,
    legacy_evidence TEXT,
    evidence_level TEXT NOT NULL DEFAULT 'ai_report',
    evidence_source TEXT NOT NULL DEFAULT 'external',
    notes TEXT,
    extra_json TEXT NOT NULL DEFAULT '{}',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_assets_external_id ON assets(external_id);
CREATE INDEX IF NOT EXISTS idx_assets_status ON assets(status);
CREATE INDEX IF NOT EXISTS idx_assets_name ON assets(name);

CREATE TABLE IF NOT EXISTS locations (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    asset_id TEXT NOT NULL REFERENCES assets(id) ON DELETE CASCADE,
    path TEXT NOT NULL,
    path_key TEXT NOT NULL,
    volume_serial INTEGER,
    volume_root TEXT,
    kind TEXT NOT NULL DEFAULT 'current',
    is_current INTEGER NOT NULL DEFAULT 0,
    observed INTEGER NOT NULL DEFAULT 0,
    evidence_level TEXT NOT NULL DEFAULT 'ai_report',
    created_at TEXT NOT NULL,
    UNIQUE(asset_id, path_key, kind)
);
CREATE INDEX IF NOT EXISTS idx_locations_current ON locations(asset_id, is_current);
CREATE INDEX IF NOT EXISTS idx_locations_path_key ON locations(path_key);

CREATE TABLE IF NOT EXISTS operations (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    operation_id TEXT NOT NULL,
    asset_id TEXT,
    plan_id TEXT,
    kind TEXT NOT NULL,
    status TEXT NOT NULL,
    action TEXT,
    evidence_level TEXT,
    evidence_source TEXT NOT NULL DEFAULT 'dk',
    path_before TEXT,
    path_after TEXT,
    details_json TEXT NOT NULL DEFAULT '{}',
    created_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_operations_asset ON operations(asset_id, id);
CREATE INDEX IF NOT EXISTS idx_operations_plan ON operations(plan_id, id);

CREATE TABLE IF NOT EXISTS policies (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    rule_key TEXT NOT NULL UNIQUE,
    path TEXT NOT NULL,
    path_key TEXT NOT NULL,
    rule_type TEXT NOT NULL DEFAULT 'protected',
    mode TEXT,
    risk TEXT,
    reason TEXT,
    recursive INTEGER NOT NULL DEFAULT 1,
    source TEXT NOT NULL DEFAULT 'builtin',
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS plans (
    plan_id TEXT PRIMARY KEY,
    asset_id TEXT NOT NULL REFERENCES assets(id),
    source_path TEXT NOT NULL,
    source_path_key TEXT NOT NULL,
    target_path TEXT NOT NULL,
    target_path_key TEXT NOT NULL,
    source_volume_serial INTEGER,
    target_volume_serial INTEGER,
    cross_volume INTEGER NOT NULL DEFAULT 0,
    manifest_json TEXT NOT NULL,
    scope_roots_json TEXT NOT NULL,
    preflight_json TEXT NOT NULL,
    status TEXT NOT NULL,
    backup_path TEXT,
    staging_path TEXT,
    approval_text TEXT,
    plan_json TEXT NOT NULL,
    plan_file TEXT,
    last_error TEXT,
    version INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_plans_asset ON plans(asset_id, created_at);
CREATE INDEX IF NOT EXISTS idx_plans_status ON plans(status);
"#,
    )?;
    conn.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    Ok(())
}

pub const BUILTIN_PROTECTED: &[(&str, &str, &str)] = &[
    ("C:\\Windows", "Windows system directory", "R4"),
    (
        "C:\\Program Files",
        "Windows system Program Files directory",
        "R4",
    ),
    (
        "C:\\Program Files (x86)",
        "Windows system Program Files (x86) directory",
        "R4",
    ),
    (
        "E:\\00_Management",
        "Existing E-drive management files (read-only to DeskKeeper)",
        "R3",
    ),
];

pub fn ensure_builtin_policies(conn: &Connection) -> Result<()> {
    let ts = now_rfc3339();
    for (path, reason, risk) in BUILTIN_PROTECTED {
        let p = PathBuf::from(path);
        let pk = path_key_str(&p);
        let rule_key = format!("builtin:{pk}");
        conn.execute(
            "INSERT OR IGNORE INTO policies (rule_key, path, path_key, rule_type, mode, risk, reason, recursive, source, created_at)
             VALUES (?1, ?2, ?3, 'protected', 'fixed_path', ?4, ?5, 1, 'builtin', ?6)",
            params![rule_key, display_path(&p), pk, risk, reason, ts],
        )?;
    }
    Ok(())
}

pub fn init_database(paths: &DbPaths, allowed_roots: &[String]) -> Result<(bool, AppConfig)> {
    let existed = paths.db_path.exists();
    if let Some(parent) = paths.db_path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::create_dir_all(&paths.plan_dir)?;
    let mut cfg = load_config(&paths.data_dir)?;
    for r in allowed_roots {
        let abs = normalize_abs(Path::new(r))?;
        let disp = display_path(&abs);
        if !cfg
            .allowed_roots
            .iter()
            .any(|x| x.eq_ignore_ascii_case(&disp))
        {
            cfg.allowed_roots.push(disp);
        }
    }
    save_config(&paths.data_dir, &cfg)?;
    let mut conn = open_connection(&paths.db_path, false)?;
    let tx = conn.transaction()?;
    tx.execute_batch("PRAGMA foreign_keys = ON;")?;
    migrate(&tx)?;
    ensure_builtin_policies(&tx)?;
    let op_id = new_id("op");
    tx.execute(
        "INSERT INTO operations (operation_id, kind, status, evidence_level, evidence_source, details_json, created_at)
         VALUES (?1, 'init', 'success', 'path_observed', 'dk', ?2, ?3)",
        params![
            op_id,
            json!({ "created_new_db": !existed, "schema_version": SCHEMA_VERSION }).to_string(),
            now_rfc3339()
        ],
    )?;
    tx.commit()?;
    Ok((!existed, cfg))
}

#[allow(clippy::too_many_arguments)]
pub fn insert_operation(
    conn: &Connection,
    op_id: &str,
    asset_id: Option<&str>,
    plan_id: Option<&str>,
    kind: &str,
    status: &str,
    action: Option<&str>,
    evidence_level: Option<&str>,
    evidence_source: &str,
    path_before: Option<&str>,
    path_after: Option<&str>,
    details: &Value,
) -> Result<()> {
    conn.execute(
        "INSERT INTO operations (operation_id, asset_id, plan_id, kind, status, action, evidence_level, evidence_source, path_before, path_after, details_json, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        params![
            op_id,
            asset_id,
            plan_id,
            kind,
            status,
            action,
            evidence_level,
            evidence_source,
            path_before,
            path_after,
            details.to_string(),
            now_rfc3339()
        ],
    )?;
    Ok(())
}

pub struct NewAsset {
    pub name: String,
    pub asset_type: String,
    pub status: String,
    pub scope: Option<String>,
    pub risk: Option<String>,
    pub external_id: Option<String>,
    pub path: Option<String>,
    pub dedup_scope: String, // 'manual' or source file identity
    pub source: String,
    pub source_ref: Option<String>,
    pub source_sha256: Option<String>,
    pub legacy_evidence: Option<String>,
    pub evidence_level: String,
    pub evidence_source: String,
    pub notes: Option<String>,
    pub extra_json: Value,
    pub prior_paths: Vec<(String, String)>, // (path, kind: original/prior)
}

pub fn compute_dedup_key(
    external_id: Option<&str>,
    dedup_scope: &str,
    path: Option<&Path>,
    volume_serial: Option<u32>,
) -> String {
    if let Some(ext) = external_id.filter(|s| !s.trim().is_empty()) {
        let scope_clean = dedup_scope.trim().to_lowercase();
        return format!(
            "ext:{}:{}:vol{}",
            scope_clean,
            ext.trim(),
            volume_serial
                .map(|s| s.to_string())
                .unwrap_or_else(|| "0".into())
        );
    }
    if let Some(p) = path {
        let pk = path_key_str(p);
        return format!(
            "path:vol{}:{}",
            volume_serial
                .map(|s| s.to_string())
                .unwrap_or_else(|| "0".into()),
            pk
        );
    }
    format!("uuid:{}", new_uuid())
}

pub fn upsert_asset_tx(
    tx: &Transaction<'_>,
    spec: &NewAsset,
    update_existing: bool,
) -> Result<(AssetRecord, bool)> {
    let abs_path = match &spec.path {
        Some(p) => Some(normalize_abs(Path::new(p))?),
        None => None,
    };
    let vol_serial = abs_path.as_ref().and_then(|p| volume_serial_of(p));
    let dedup_key = compute_dedup_key(
        spec.external_id.as_deref(),
        &spec.dedup_scope,
        abs_path.as_deref(),
        vol_serial,
    );
    let ts = now_rfc3339();

    let existing_id: Option<String> = tx
        .query_row(
            "SELECT id FROM assets WHERE dedup_key = ?1",
            params![dedup_key],
            |r| r.get(0),
        )
        .optional()?;

    if let Some(id) = existing_id {
        if update_existing {
            tx.execute(
                "UPDATE assets SET name=?1, asset_type=?2, status=?3, scope=COALESCE(?4, scope),
                 risk=COALESCE(?5, risk), legacy_evidence=COALESCE(?6, legacy_evidence),
                 evidence_level=?7, evidence_source=?8, notes=COALESCE(?9, notes),
                 extra_json=?10, updated_at=?11 WHERE id=?12",
                params![
                    spec.name,
                    spec.asset_type,
                    spec.status,
                    spec.scope,
                    spec.risk,
                    spec.legacy_evidence,
                    spec.evidence_level,
                    spec.evidence_source,
                    spec.notes,
                    spec.extra_json.to_string(),
                    ts,
                    id
                ],
            )?;
            if let Some(ap) = &abs_path {
                set_current_location_tx(tx, &id, &display_path(ap), true, &spec.evidence_level)?;
            }
            for (pp, kind) in &spec.prior_paths {
                add_noncurrent_location_tx(tx, &id, pp, kind, false, "ai_report")?;
            }
        }
        let rec = get_asset_tx(tx, &id)?;
        return Ok((rec, false));
    }

    let id = new_id("asset");
    tx.execute(
        "INSERT INTO assets (id, external_id, name, asset_type, status, scope, risk, dedup_key, source, source_ref, source_sha256, legacy_evidence, evidence_level, evidence_source, notes, extra_json, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)",
        params![
            id,
            spec.external_id,
            spec.name,
            spec.asset_type,
            spec.status,
            spec.scope,
            spec.risk,
            dedup_key,
            spec.source,
            spec.source_ref,
            spec.source_sha256,
            spec.legacy_evidence,
            spec.evidence_level,
            spec.evidence_source,
            spec.notes,
            spec.extra_json.to_string(),
            ts,
            ts
        ],
    )?;
    if let Some(ap) = &abs_path {
        let exists = ap.exists();
        set_current_location_tx(tx, &id, &display_path(ap), exists, &spec.evidence_level)?;
    }
    for (pp, kind) in &spec.prior_paths {
        add_noncurrent_location_tx(tx, &id, pp, kind, false, "ai_report")?;
    }
    let rec = get_asset_tx(tx, &id)?;
    Ok((rec, true))
}

pub fn set_current_location_tx(
    tx: &Transaction<'_>,
    asset_id: &str,
    new_path: &str,
    observed: bool,
    evidence_level: &str,
) -> Result<()> {
    let p = Path::new(new_path);
    let pk = path_key_str(p);
    let vol_serial = volume_serial_of(p).map(i64::from);
    let vol_root = volume_root_str(p);

    // If already the current location, just refresh observation flags.
    let same_current: bool = tx.query_row(
        "SELECT COUNT(1) FROM locations WHERE asset_id=?1 AND path_key=?2 AND is_current=1",
        params![asset_id, pk],
        |r| r.get::<_, i64>(0),
    )? > 0;
    if same_current {
        tx.execute(
            "UPDATE locations SET observed=?3, evidence_level=?4 WHERE asset_id=?1 AND path_key=?2 AND is_current=1",
            params![asset_id, pk, if observed { 1 } else { 0 }, evidence_level],
        )?;
        return Ok(());
    }

    // Coalesce any older moved_from markers so demoting current rows to 'moved_from'
    // never violates UNIQUE(asset_id, path_key, kind). Every distinct path stays recorded.
    tx.execute(
        "DELETE FROM locations WHERE asset_id=?1 AND is_current=0 AND kind='moved_from'",
        params![asset_id],
    )?;
    tx.execute(
        "UPDATE locations SET is_current=0, kind = CASE WHEN kind='current' THEN 'moved_from' ELSE kind END WHERE asset_id=?1 AND is_current=1",
        params![asset_id],
    )?;
    // Remove a non-current row of identical kind/path so UNIQUE(asset_id, path_key, kind) holds.
    tx.execute(
        "DELETE FROM locations WHERE asset_id=?1 AND path_key=?2 AND kind='current' AND is_current=0",
        params![asset_id, pk],
    )?;
    tx.execute(
        "INSERT INTO locations (asset_id, path, path_key, volume_serial, volume_root, kind, is_current, observed, evidence_level, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, 'current', 1, ?6, ?7, ?8)",
        params![
            asset_id,
            new_path,
            pk,
            vol_serial,
            vol_root,
            if observed { 1 } else { 0 },
            evidence_level,
            now_rfc3339()
        ],
    )?;
    Ok(())
}

pub fn add_noncurrent_location_tx(
    tx: &Transaction<'_>,
    asset_id: &str,
    path: &str,
    kind: &str,
    observed: bool,
    evidence_level: &str,
) -> Result<()> {
    let abs = normalize_abs(Path::new(path))?;
    let disp = display_path(&abs);
    let pk = path_key_str(&abs);
    let vol_serial = volume_serial_of(&abs).map(i64::from);
    let vol_root = volume_root_str(&abs);
    tx.execute(
        "INSERT INTO locations (asset_id, path, path_key, volume_serial, volume_root, kind, is_current, observed, evidence_level, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0, ?7, ?8, ?9)
         ON CONFLICT(asset_id, path_key, kind) DO NOTHING",
        params![
            asset_id,
            disp,
            pk,
            vol_serial,
            vol_root,
            kind,
            if observed { 1 } else { 0 },
            evidence_level,
            now_rfc3339()
        ],
    )?;
    Ok(())
}

const ASSET_SELECT: &str = "
SELECT a.id, a.external_id, a.name, a.asset_type, a.status, a.scope, a.risk, a.dedup_key,
       a.source, a.source_ref, a.source_sha256, a.legacy_evidence, a.evidence_level,
       a.evidence_source, a.notes, a.extra_json, a.created_at, a.updated_at,
       (SELECT l.path FROM locations l WHERE l.asset_id=a.id AND l.is_current=1 ORDER BY l.id DESC LIMIT 1) AS current_path,
       (SELECT l.volume_serial FROM locations l WHERE l.asset_id=a.id AND l.is_current=1 ORDER BY l.id DESC LIMIT 1) AS volume_serial
FROM assets a";

fn map_asset_row(row: &Row<'_>) -> rusqlite::Result<AssetRecord> {
    let extra_s: String = row.get(15)?;
    Ok(AssetRecord {
        id: row.get(0)?,
        external_id: row.get(1)?,
        name: row.get(2)?,
        asset_type: row.get(3)?,
        status: row.get(4)?,
        scope: row.get(5)?,
        risk: row.get(6)?,
        dedup_key: row.get(7)?,
        source: row.get(8)?,
        source_ref: row.get(9)?,
        source_sha256: row.get(10)?,
        legacy_evidence: row.get(11)?,
        evidence_level: row.get(12)?,
        evidence_source: row.get(13)?,
        notes: row.get(14)?,
        extra_json: serde_json::from_str(&extra_s).unwrap_or(Value::Null),
        created_at: row.get(16)?,
        updated_at: row.get(17)?,
        current_path: row.get(18)?,
        volume_serial: row.get::<_, Option<i64>>(19)?.map(|v| v as u32),
    })
}

pub fn get_asset_tx(conn: &Connection, id: &str) -> Result<AssetRecord> {
    let sql = format!("{ASSET_SELECT} WHERE a.id = ?1");
    conn.query_row(&sql, params![id], map_asset_row)
        .map_err(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => {
                DkError::not_found(format!("Asset not found by ID: {id}"), json!({ "id": id }))
            }
            other => DkError::from(other),
        })
}

pub fn find_asset_by_ref(conn: &Connection, ident: &str) -> Result<AssetRecord> {
    // Try primary id first, then exact external_id (unique-ish, prefer non-ambiguous).
    let by_id: Option<AssetRecord> = conn
        .query_row(
            &format!("{ASSET_SELECT} WHERE a.id = ?1"),
            params![ident],
            map_asset_row,
        )
        .optional()?;
    if let Some(a) = by_id {
        return Ok(a);
    }
    let mut stmt = conn.prepare(&format!(
        "{ASSET_SELECT} WHERE a.external_id = ?1 ORDER BY a.created_at ASC LIMIT 2"
    ))?;
    let rows = stmt
        .query_map(params![ident], map_asset_row)?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    if rows.len() == 1 {
        return Ok(rows.into_iter().next().unwrap());
    }
    if rows.len() > 1 {
        return Err(DkError::conflict(
            format!("External ID '{ident}' matches multiple assets; use the dk asset ID instead"),
            json!({ "matches": rows.iter().map(|r| &r.id).collect::<Vec<_>>() }),
        ));
    }
    Err(DkError::not_found(
        format!("Asset not found: {ident}"),
        json!({ "query": ident }),
    ))
}

pub fn list_assets(
    conn: &Connection,
    status: Option<&str>,
    asset_type: Option<&str>,
    query: Option<&str>,
    include_archived: bool,
    limit: usize,
    offset: usize,
) -> Result<Vec<AssetRecord>> {
    let mut sql = format!("{ASSET_SELECT} WHERE 1=1");
    let mut p: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::new();
    if let Some(st) = status {
        p.push(Box::new(st.to_string()));
        sql.push_str(&format!(" AND a.status = ?{}", p.len()));
    } else if !include_archived {
        sql.push_str(" AND a.status NOT IN ('archived', 'deleted')");
    }
    if let Some(t) = asset_type {
        p.push(Box::new(t.to_string()));
        sql.push_str(&format!(" AND a.asset_type = ?{}", p.len()));
    }
    if let Some(q) = query.filter(|s| !s.trim().is_empty()) {
        let like = format!("%{}%", q.to_lowercase());
        p.push(Box::new(like));
        let idx = p.len();
        sql.push_str(&format!(
            " AND (LOWER(a.name) LIKE ?{idx} OR LOWER(a.id) LIKE ?{idx} OR LOWER(COALESCE(a.external_id,'')) LIKE ?{idx} OR EXISTS (SELECT 1 FROM locations l WHERE l.asset_id=a.id AND LOWER(l.path) LIKE ?{idx}))"
        ));
    }
    sql.push_str(" ORDER BY a.created_at ASC, a.id ASC");
    p.push(Box::new(limit as i64));
    sql.push_str(&format!(" LIMIT ?{}", p.len()));
    p.push(Box::new(offset as i64));
    sql.push_str(&format!(" OFFSET ?{}", p.len()));
    let refs: Vec<&dyn rusqlite::types::ToSql> = p.iter().map(|b| b.as_ref()).collect();
    let mut stmt = conn.prepare(&sql)?;
    let out = stmt
        .query_map(refs.as_slice(), map_asset_row)?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(out)
}

pub fn list_locations(conn: &Connection, asset_id: &str) -> Result<Vec<LocationRecord>> {
    let mut stmt = conn.prepare(
        "SELECT id, asset_id, path, volume_serial, volume_root, kind, is_current, observed, evidence_level, created_at
         FROM locations WHERE asset_id=?1 ORDER BY id ASC",
    )?;
    let out = stmt
        .query_map(params![asset_id], |r| {
            Ok(LocationRecord {
                id: r.get(0)?,
                asset_id: r.get(1)?,
                path: r.get(2)?,
                volume_serial: r.get::<_, Option<i64>>(3)?.map(|v| v as u32),
                volume_root: r.get(4)?,
                kind: r.get(5)?,
                is_current: r.get::<_, i64>(6)? != 0,
                observed: r.get::<_, i64>(7)? != 0,
                evidence_level: r.get(8)?,
                created_at: r.get(9)?,
            })
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(out)
}

pub fn list_operations(
    conn: &Connection,
    asset_id: Option<&str>,
    plan_id: Option<&str>,
    limit: usize,
) -> Result<Vec<OperationRecord>> {
    let mut sql = String::from(
        "SELECT id, operation_id, asset_id, plan_id, kind, status, action, evidence_level, evidence_source, path_before, path_after, details_json, created_at FROM operations WHERE 1=1",
    );
    let mut p: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::new();
    if let Some(a) = asset_id {
        p.push(Box::new(a.to_string()));
        sql.push_str(&format!(" AND asset_id = ?{}", p.len()));
    }
    if let Some(pl) = plan_id {
        p.push(Box::new(pl.to_string()));
        sql.push_str(&format!(" AND plan_id = ?{}", p.len()));
    }
    p.push(Box::new(limit as i64));
    sql.push_str(&format!(" ORDER BY id ASC LIMIT ?{}", p.len()));
    let refs: Vec<&dyn rusqlite::types::ToSql> = p.iter().map(|b| b.as_ref()).collect();
    let mut stmt = conn.prepare(&sql)?;
    let out = stmt
        .query_map(refs.as_slice(), |r| {
            let dj: String = r.get(11)?;
            Ok(OperationRecord {
                id: r.get(0)?,
                operation_id: r.get(1)?,
                asset_id: r.get(2)?,
                plan_id: r.get(3)?,
                kind: r.get(4)?,
                status: r.get(5)?,
                action: r.get(6)?,
                evidence_level: r.get(7)?,
                evidence_source: r.get(8)?,
                path_before: r.get(9)?,
                path_after: r.get(10)?,
                details: serde_json::from_str(&dj).unwrap_or(Value::Null),
                created_at: r.get(12)?,
            })
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(out)
}

pub fn list_policy_rules(conn: &Connection) -> Result<Vec<PolicyRule>> {
    let mut stmt = conn.prepare(
        "SELECT path, rule_type, mode, risk, reason, recursive, source FROM policies ORDER BY path_key ASC",
    )?;
    let out = stmt
        .query_map([], |r| {
            Ok(PolicyRule {
                path: r.get(0)?,
                rule_type: r.get(1)?,
                mode: r.get(2)?,
                risk: r.get(3)?,
                reason: r.get(4)?,
                recursive: r.get::<_, i64>(5)? != 0,
                source: r.get(6)?,
            })
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(out)
}

pub fn upsert_policy_rule(conn: &Connection, rule: &PolicyRule) -> Result<()> {
    let p = PathBuf::from(&rule.path);
    let disp = display_path(&p);
    let pk = path_key_str(&p);
    let rule_key = format!("{}:{}", rule.source, pk);
    conn.execute(
        "INSERT INTO policies (rule_key, path, path_key, rule_type, mode, risk, reason, recursive, source, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
         ON CONFLICT(rule_key) DO UPDATE SET mode=excluded.mode, risk=excluded.risk, reason=excluded.reason, recursive=excluded.recursive",
        params![
            rule_key,
            disp,
            pk,
            rule.rule_type,
            rule.mode,
            rule.risk,
            rule.reason,
            if rule.recursive { 1 } else { 0 },
            rule.source,
            now_rfc3339()
        ],
    )?;
    Ok(())
}

pub fn get_plan_row(conn: &Connection, plan_id: &str) -> Result<PlanSummary> {
    conn.query_row(
        "SELECT plan_id, asset_id, source_path, target_path, status, cross_volume, backup_path, staging_path, last_error, created_at, updated_at FROM plans WHERE plan_id=?1",
        params![plan_id],
        |r| {
            Ok(PlanSummary {
                plan_id: r.get(0)?,
                asset_id: r.get(1)?,
                source_path: r.get(2)?,
                target_path: r.get(3)?,
                status: r.get(4)?,
                cross_volume: r.get::<_, i64>(5)? != 0,
                backup_path: r.get(6)?,
                staging_path: r.get(7)?,
                last_error: r.get(8)?,
                created_at: r.get(9)?,
                updated_at: r.get(10)?,
            })
        },
    )
    .map_err(|e| match e {
        rusqlite::Error::QueryReturnedNoRows => DkError::not_found(
            format!("Migration plan not found: {plan_id}"),
            json!({ "plan_id": plan_id }),
        ),
        other => DkError::from(other),
    })
}

pub fn list_plans(
    conn: &Connection,
    status: Option<&str>,
    limit: usize,
) -> Result<Vec<PlanSummary>> {
    let base = "SELECT plan_id, asset_id, source_path, target_path, status, cross_volume, backup_path, staging_path, last_error, created_at, updated_at FROM plans";
    let mut out = Vec::new();
    match status {
        Some(st) => {
            let mut stmt = conn.prepare(&format!(
                "{base} WHERE status=?1 ORDER BY created_at DESC LIMIT ?2"
            ))?;
            let v = stmt.query_map(params![st, limit as i64], map_plan_row)?;
            out.extend(v.collect::<std::result::Result<Vec<_>, _>>()?);
        }
        None => {
            let mut stmt = conn.prepare(&format!("{base} ORDER BY created_at DESC LIMIT ?1"))?;
            let v = stmt.query_map(params![limit as i64], map_plan_row)?;
            out.extend(v.collect::<std::result::Result<Vec<_>, _>>()?);
        }
    }
    Ok(out)
}

fn map_plan_row(r: &Row<'_>) -> rusqlite::Result<PlanSummary> {
    Ok(PlanSummary {
        plan_id: r.get(0)?,
        asset_id: r.get(1)?,
        source_path: r.get(2)?,
        target_path: r.get(3)?,
        status: r.get(4)?,
        cross_volume: r.get::<_, i64>(5)? != 0,
        backup_path: r.get(6)?,
        staging_path: r.get(7)?,
        last_error: r.get(8)?,
        created_at: r.get(9)?,
        updated_at: r.get(10)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dedup_key_separates_devices_and_normalizes_case() {
        let p = Path::new(r"E:\Same\Asset");
        let k1 = compute_dedup_key(None, "manual", Some(p), Some(111));
        let k2 = compute_dedup_key(None, "manual", Some(Path::new(r"e:\same\asset")), Some(111));
        let k_other_dev = compute_dedup_key(None, "manual", Some(p), Some(222));
        assert_eq!(k1, k2, "same volume + case-insensitive path should dedup");
        assert_ne!(
            k1, k_other_dev,
            "same drive letter/path on different volume serials must not conflate"
        );
        let e1 = compute_dedup_key(Some("app-1"), "registry", Some(p), Some(111));
        let e2 = compute_dedup_key(Some("app-1"), "registry", None, Some(111));
        assert_eq!(
            e1, e2,
            "external id + volume serial dominates for registry imports"
        );
    }
}
