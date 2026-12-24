use crate::db::{list_policy_rules, upsert_policy_rule, AppConfig};
use crate::error::{DkError, Result};
use crate::paths::{
    display_path, find_reparse_ancestor, key_is_within, normalize_abs, path_key_str, volume_root_of,
};
use crate::types::PolicyRule;
use rusqlite::Connection;
use serde::Deserialize;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

#[derive(Debug, Default, Deserialize)]
pub struct PolicyYaml {
    pub schema_version: Option<serde_yaml::Value>,
    pub policy_revision: Option<serde_yaml::Value>,
    pub protected_paths: Option<Vec<ProtectedYaml>>,
    pub system_managed_roots: Option<Vec<String>>,
    pub managed_roots: Option<Vec<ManagedRootYaml>>,
    pub compatibility_junctions: Option<Vec<JunctionYaml>>,
}

#[derive(Debug, Deserialize)]
pub struct ProtectedYaml {
    pub path: String,
    pub mode: Option<String>,
    pub risk: Option<String>,
    pub reason: Option<String>,
    pub recursive: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub struct ManagedRootYaml {
    pub path: String,
    pub role: Option<String>,
    pub description: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct JunctionYaml {
    pub path: String,
    pub target: Option<String>,
    pub reason: Option<String>,
}

pub fn import_policy_yaml(conn: &Connection, yaml_path: &Path) -> Result<Value> {
    let abs = normalize_abs(yaml_path)?;
    let text = std::fs::read_to_string(&abs).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            DkError::not_found(
                format!("Policy YAML not found: {}", abs.display()),
                json!({ "path": abs.display().to_string() }),
            )
        } else {
            DkError::internal(format!("Cannot read policy YAML {}: {e}", abs.display()))
        }
    })?;
    let parsed: PolicyYaml = serde_yaml::from_str(&text).map_err(|e| {
        DkError::format(
            format!("Invalid policy YAML: {e}"),
            json!({ "path": abs.display().to_string() }),
        )
    })?;
    let source_tag = format!("policy_yaml:{}", path_key_str(&abs));
    let mut count = 0usize;
    if let Some(pp) = parsed.protected_paths {
        for item in pp {
            upsert_policy_rule(
                conn,
                &PolicyRule {
                    path: item.path,
                    rule_type: "protected".to_string(),
                    mode: item.mode,
                    risk: item.risk,
                    reason: item.reason,
                    recursive: item.recursive.unwrap_or(true),
                    source: source_tag.clone(),
                },
            )?;
            count += 1;
        }
    }
    if let Some(sys) = parsed.system_managed_roots {
        for p in sys {
            upsert_policy_rule(
                conn,
                &PolicyRule {
                    path: p,
                    rule_type: "protected".to_string(),
                    mode: Some("system_managed".to_string()),
                    risk: Some("R4".to_string()),
                    reason: Some("policy.yaml system_managed_roots".to_string()),
                    recursive: true,
                    source: source_tag.clone(),
                },
            )?;
            count += 1;
        }
    }
    let mut junctions_count = 0usize;
    if let Some(juncs) = &parsed.compatibility_junctions {
        for j in juncs {
            upsert_policy_rule(
                conn,
                &PolicyRule {
                    path: j.path.clone(),
                    rule_type: "protected".to_string(),
                    mode: Some("compatibility_junction".to_string()),
                    risk: Some("R2".to_string()),
                    reason: Some(format!(
                        "Compatibility junction (target: {}): {}",
                        j.target.as_deref().unwrap_or("unknown"),
                        j.reason.as_deref().unwrap_or("preserve junction")
                    )),
                    recursive: false,
                    source: source_tag.clone(),
                },
            )?;
            junctions_count += 1;
        }
    }

    let managed_summary: Vec<Value> = parsed
        .managed_roots
        .as_ref()
        .map(|list| {
            list.iter()
                .map(|m| json!({ "path": m.path, "role": m.role, "description": m.description }))
                .collect()
        })
        .unwrap_or_default();

    Ok(json!({
        "policy_file": abs.display().to_string(),
        "schema_version": parsed.schema_version,
        "policy_revision": parsed.policy_revision,
        "rules_imported_or_updated": count + junctions_count,
        "protected_and_system_rules": count,
        "compatibility_junctions_imported_as_rules": junctions_count,
        "managed_roots_declared": managed_summary.len(),
        "managed_roots": managed_summary,
        "source_written": false,
    }))
}

pub struct PathGuard {
    pub rules: Vec<PolicyRule>,
    pub scope_roots: Vec<PathBuf>,
}

impl PathGuard {
    pub fn from_db(conn: &Connection, config: &AppConfig, cli_scope: &[String]) -> Result<Self> {
        let rules = list_policy_rules(conn)?;
        let scope_src = if !cli_scope.is_empty() {
            cli_scope.to_vec()
        } else {
            config.allowed_roots.clone()
        };
        let mut scope_roots = Vec::new();
        for s in &scope_src {
            scope_roots.push(normalize_abs(Path::new(s))?);
        }
        Ok(Self { rules, scope_roots })
    }

    fn is_volume_root(&self, p: &Path) -> bool {
        match volume_root_of(p) {
            Some(vr) => path_key_str(&vr) == path_key_str(p),
            None => false,
        }
    }

    fn has_system_component(&self, p: &Path) -> bool {
        for comp in p.components() {
            let s = comp.as_os_str().to_string_lossy().to_lowercase();
            if s == "$recycle.bin" || s == "system volume information" {
                return true;
            }
        }
        false
    }

    pub fn check_source(&self, src: &Path) -> Result<()> {
        if self.is_volume_root(src) {
            return Err(DkError::policy(
                format!("Refusing to move a volume root: {}", display_path(src)),
                json!({ "path": display_path(src), "reason": "volume_root_forbidden" }),
            ));
        }
        if self.has_system_component(src) {
            return Err(DkError::policy(
                format!(
                    "Refusing system-managed recycle/volume path: {}",
                    display_path(src)
                ),
                json!({ "path": display_path(src), "reason": "system_managed_path" }),
            ));
        }
        if let Some(anc) = find_reparse_ancestor(src)? {
            return Err(DkError::policy(
                format!(
                    "Source or one of its ancestors is a reparse point: {}",
                    anc.display()
                ),
                json!({ "path": display_path(src), "reparse_point": display_path(&anc), "reason": "reparse_ancestor" }),
            ));
        }
        self.check_scope(src)?;
        for r in &self.rules {
            let rk = crate::paths::path_key_str(&normalize_abs(Path::new(&r.path))?);
            let sk = path_key_str(src);
            // Direct hit (or inside protected path).
            if (rk == sk) || (r.recursive && key_is_within(&sk, &rk)) {
                return Err(DkError::policy(
                    format!(
                        "Source is protected by policy rule ({}): {}",
                        r.reason.as_deref().unwrap_or("protected"),
                        display_path(src)
                    ),
                    json!({
                        "path": display_path(src),
                        "matched_rule": r.path,
                        "risk": r.risk,
                        "mode": r.mode,
                        "reason": "protected_source",
                    }),
                ));
            }
            // A directory that contains a protected path must not be moved wholesale.
            if r.recursive && sk != rk && key_is_within(&rk, &sk) {
                return Err(DkError::policy(
                    format!(
                        "Source directory contains a protected path ({}): {}",
                        r.path,
                        display_path(src)
                    ),
                    json!({
                        "path": display_path(src),
                        "contained_protected": r.path,
                        "reason": "contains_protected_path",
                    }),
                ));
            }
        }
        Ok(())
    }

    pub fn check_target(&self, src: &Path, target: &Path) -> Result<()> {
        if self.is_volume_root(target) {
            return Err(DkError::policy(
                format!("Refusing volume root as target: {}", display_path(target)),
                json!({ "path": display_path(target), "reason": "volume_root_target" }),
            ));
        }
        if self.has_system_component(target) {
            return Err(DkError::policy(
                format!("Refusing system-managed target: {}", display_path(target)),
                json!({ "path": display_path(target), "reason": "system_managed_target" }),
            ));
        }
        let sk = path_key_str(src);
        let tk = path_key_str(target);
        if sk == tk {
            return Err(DkError::policy(
                "Source and target paths are identical",
                json!({ "source": sk, "target": tk, "reason": "same_path" }),
            ));
        }
        if key_is_within(&tk, &sk) {
            return Err(DkError::policy(
                "Target is inside source directory (recursive move forbidden)",
                json!({ "source": display_path(src), "target": display_path(target), "reason": "target_inside_source" }),
            ));
        }
        if key_is_within(&sk, &tk) {
            return Err(DkError::policy(
                "Target is an ancestor of source directory",
                json!({ "source": display_path(src), "target": display_path(target), "reason": "target_ancestor_of_source" }),
            ));
        }
        // Check target and its existing ancestors for reparse points.
        let mut probe = target.to_path_buf();
        while !probe.exists() {
            if !probe.pop() {
                break;
            }
        }
        if let Some(anc) = find_reparse_ancestor(&probe)? {
            return Err(DkError::policy(
                format!("Target ancestor is a reparse point: {}", anc.display()),
                json!({ "reparse_point": display_path(&anc), "reason": "target_reparse_ancestor" }),
            ));
        }
        // Target parent must exist or be creatable on an existing volume.
        let vol_root = volume_root_of(target);
        if let Some(vr) = &vol_root {
            if !vr.exists() {
                return Err(DkError::policy(
                    format!("Target volume is not available: {}", vr.display()),
                    json!({ "volume_root": vr.display().to_string(), "reason": "target_volume_missing" }),
                ));
            }
        }
        // If target itself already exists, it is a conflict (never overwrite) and also must not be a reparse point.
        if target.exists() {
            return Err(DkError::conflict(
                format!(
                    "Target already exists (overwrite is forbidden): {}",
                    display_path(target)
                ),
                json!({ "target": display_path(target), "reason": "target_exists" }),
            ));
        }
        for r in &self.rules {
            let rk = crate::paths::path_key_str(&normalize_abs(Path::new(&r.path))?);
            if rk == tk || (r.recursive && key_is_within(&tk, &rk)) {
                return Err(DkError::policy(
                    format!(
                        "Target is inside a protected path ({}): {}",
                        r.reason.as_deref().unwrap_or("protected"),
                        display_path(target)
                    ),
                    json!({
                        "target": display_path(target),
                        "matched_rule": r.path,
                        "risk": r.risk,
                        "reason": "protected_target",
                    }),
                ));
            }
        }
        self.check_scope(target)?;
        Ok(())
    }

    fn check_scope(&self, p: &Path) -> Result<()> {
        // Filesystem writes without an effective non-empty scope are refused by default.
        if self.scope_roots.is_empty() {
            return Err(DkError::policy(
                format!(
                    "No effective scope roots configured; refusing path without explicit scope: {}",
                    display_path(p)
                ),
                json!({ "path": display_path(p), "reason": "missing_effective_scope" }),
            ));
        }
        for root in &self.scope_roots {
            if crate::paths::is_reparse_point(root)? {
                return Err(DkError::policy(
                    format!("Scope root is a reparse point: {}", display_path(root)),
                    json!({ "scope_root": display_path(root), "reason": "scope_root_reparse_point" }),
                ));
            }
        }
        let pk = path_key_str(p);
        let ok = self
            .scope_roots
            .iter()
            .any(|root| path_key_str(root) != pk && key_is_within(&pk, &path_key_str(root)));
        if !ok {
            return Err(DkError::policy(
                format!(
                    "Path is outside the authorized scope roots: {}",
                    display_path(p)
                ),
                json!({
                    "path": display_path(p),
                    "scope_roots": self.scope_roots.iter().map(|r| display_path(r)).collect::<Vec<_>>(),
                    "reason": "out_of_scope",
                }),
            ));
        }
        Ok(())
    }

    /// Safety checks for any filesystem write location (staging dir, backup path,
    /// recovery destination): non-volume-root, non-system, no reparse ancestors,
    /// non-protected, and inside non-empty effective scope roots. Does NOT check
    /// target-exists conflict (callers enforce existence rules per phase).
    pub fn check_write_location(&self, p: &Path) -> Result<()> {
        if self.is_volume_root(p) {
            return Err(DkError::policy(
                format!("Volume root cannot be a write target: {}", display_path(p)),
                json!({ "path": display_path(p), "reason": "volume_root_write_location" }),
            ));
        }
        if self.has_system_component(p) {
            return Err(DkError::policy(
                format!(
                    "System-managed path cannot be a write target: {}",
                    display_path(p)
                ),
                json!({ "path": display_path(p), "reason": "system_managed_write_location" }),
            ));
        }
        if let Some(anc) = find_reparse_ancestor(p)? {
            return Err(DkError::policy(
                format!(
                    "Write location has a reparse point ancestor: {}",
                    anc.display()
                ),
                json!({ "path": display_path(p), "reparse_point": display_path(&anc), "reason": "write_reparse_ancestor" }),
            ));
        }
        let pk = path_key_str(p);
        for r in &self.rules {
            let rk = crate::paths::path_key_str(&normalize_abs(Path::new(&r.path))?);
            if rk == pk || (r.recursive && key_is_within(&pk, &rk)) {
                return Err(DkError::policy(
                    format!(
                        "Write location is inside protected path ({}): {}",
                        r.reason.as_deref().unwrap_or("protected"),
                        display_path(p)
                    ),
                    json!({ "path": display_path(p), "matched_rule": r.path, "reason": "protected_write_location" }),
                ));
            }
        }
        self.check_scope(p)?;
        Ok(())
    }
}
