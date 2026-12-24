mod cli;
mod db;
mod error;
mod importer;
mod manifest;
mod migration;
mod ops;
mod paths;
mod policy;
mod testhooks;
mod types;

use clap::Parser;
use cli::{Cli, Commands};
use db::{list_plans, resolve_paths, DbPaths};
use error::{exit, DkError, Result};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

struct Ctx {
    paths: DbPaths,
    conn: rusqlite::Connection,
}

fn main() {
    let raw_args: Vec<std::ffi::OsString> = std::env::args_os().collect();
    let wants_json = raw_args.iter().any(|a| a == "--json");

    let cli = match Cli::try_parse() {
        Ok(c) => c,
        Err(e) => {
            let is_help_or_version = matches!(
                e.kind(),
                clap::error::ErrorKind::DisplayHelp | clap::error::ErrorKind::DisplayVersion
            );
            if is_help_or_version {
                let _ = e.print();
                std::process::exit(0);
            }
            if wants_json {
                let body = json!({
                    "ok": false,
                    "command": "cli",
                    "exit_code": exit::USAGE,
                    "error": {
                        "kind": "usage_error",
                        "message": e.to_string(),
                        "exit_code": exit::USAGE,
                        "details": {},
                    }
                });
                println!(
                    "{}",
                    serde_json::to_string_pretty(&body).unwrap_or_default()
                );
                std::process::exit(exit::USAGE);
            }
            let _ = e.print();
            std::process::exit(exit::USAGE);
        }
    };

    let json_out = cli.json;
    let command_name = command_name(&cli.command);
    let result = run(&cli);
    match result {
        Ok((data, code)) => {
            if json_out {
                let body = json!({
                    "ok": code == 0,
                    "command": command_name,
                    "exit_code": code,
                    "data": data,
                });
                println!(
                    "{}",
                    serde_json::to_string_pretty(&body).unwrap_or_default()
                );
            } else if command_name == "export" {
                if let Some(csv) = data.get("csv").and_then(Value::as_str) {
                    println!("{csv}");
                } else {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&data).unwrap_or_default()
                    );
                }
            } else {
                print_human(command_name, &data);
            }
            std::process::exit(code);
        }
        Err(err) => {
            if json_out {
                let body = json!({
                    "ok": false,
                    "command": command_name,
                    "exit_code": err.exit_code,
                    "error": err.to_body(),
                });
                println!(
                    "{}",
                    serde_json::to_string_pretty(&body).unwrap_or_default()
                );
            } else {
                eprintln!(
                    "error [{}] (exit {}): {}",
                    err.kind, err.exit_code, err.message
                );
                if !err.details.is_null() && err.details != json!({}) {
                    eprintln!("details: {}", err.details);
                }
            }
            std::process::exit(err.exit_code);
        }
    }
}

fn command_name(c: &Commands) -> &'static str {
    match c {
        Commands::Init { .. } => "init",
        Commands::Add { .. } => "add",
        Commands::List { .. } => "list",
        Commands::Find { .. } => "find",
        Commands::Info { .. } => "info",
        Commands::History { .. } => "history",
        Commands::Import { .. } => "import",
        Commands::Scan { .. } => "scan",
        Commands::Audit { .. } => "audit",
        Commands::Record { .. } => "record",
        Commands::Export { .. } => "export",
        Commands::Move { .. } => "move",
        Commands::Apply { .. } => "apply",
        Commands::Verify { .. } => "verify",
        Commands::Recover { .. } => "recover",
    }
}

fn print_human(command: &str, data: &Value) {
    println!("deskkeeper {command} ok");
    let pretty = serde_json::to_string_pretty(data).unwrap_or_else(|_| data.to_string());
    println!("{pretty}");
}

fn open_ctx(db_flag: Option<&Path>, dd_flag: Option<&Path>) -> Result<Ctx> {
    let paths = resolve_paths(db_flag, dd_flag)?;
    let conn = db::open_existing(&paths.db_path)?;
    Ok(Ctx { paths, conn })
}

fn run(cli: &Cli) -> Result<(Value, i32)> {
    // Multi-process WAL open/recovery on Windows can latch a connection-local readonly
    // flag during Btree initialization. Retrying with a brand-new Connection is proven
    // to succeed immediately; each attempt opens and drops its own fresh connections.
    let mut last_err: Option<DkError> = None;
    for attempt in 0..8u32 {
        match execute_once(cli) {
            Ok(v) => return Ok(v),
            Err(e) => {
                if !e.is_retryable_contention() || attempt == 7 {
                    return Err(e);
                }
                last_err = Some(e);
                std::thread::sleep(std::time::Duration::from_millis(
                    20 * u64::from(attempt + 1),
                ));
            }
        }
    }
    Err(last_err.unwrap_or_else(|| DkError::internal("command retry exhausted")))
}

fn execute_once(cli: &Cli) -> Result<(Value, i32)> {
    let db_flag = cli.db.as_deref();
    let dd_flag = cli.data_dir.as_deref();

    match &cli.command {
        Commands::Init { scope } => {
            let paths = resolve_paths(db_flag, dd_flag)?;
            let (created_new_db, cfg) = db::init_database(&paths, scope)?;
            Ok((
                json!({
                    "initialized": true,
                    "created_new_db": created_new_db,
                    "db_path": paths.db_path.display().to_string(),
                    "data_dir": paths.data_dir.display().to_string(),
                    "config_path": paths.config_path.display().to_string(),
                    "plan_dir": paths.plan_dir.display().to_string(),
                    "schema_version": db::SCHEMA_VERSION,
                    "config": cfg,
                    "built_in_protected_paths": db::BUILTIN_PROTECTED.iter().map(|(p, _, _)| *p).collect::<Vec<_>>(),
                }),
                exit::OK,
            ))
        }
        Commands::Add {
            name,
            path,
            external_id,
            asset_type,
            status,
            scope,
            risk,
            evidence_level,
            evidence_source,
            note,
            update_existing,
        } => {
            let mut c = open_ctx(db_flag, dd_flag)?;
            let data = ops::cmd_add(
                &mut c.conn,
                name.as_deref(),
                path.as_deref(),
                external_id.as_deref(),
                asset_type,
                status,
                scope.as_deref(),
                risk.as_deref(),
                *evidence_level,
                *evidence_source,
                note.as_deref(),
                *update_existing,
            )?;
            Ok((data, exit::OK))
        }
        Commands::List {
            status,
            asset_type,
            limit,
            offset,
            include_archived,
        } => {
            let c = open_ctx(db_flag, dd_flag)?;
            let assets = db::list_assets(
                &c.conn,
                status.as_deref(),
                asset_type.as_deref(),
                None,
                *include_archived,
                *limit,
                *offset,
            )?;
            let count = assets.len();
            Ok((json!({ "count": count, "assets": assets }), exit::OK))
        }
        Commands::Find {
            query,
            status,
            asset_type,
        } => {
            let c = open_ctx(db_flag, dd_flag)?;
            let assets = db::list_assets(
                &c.conn,
                status.as_deref(),
                asset_type.as_deref(),
                Some(query.as_str()),
                true,
                1000,
                0,
            )?;
            Ok((
                json!({ "query": query, "count": assets.len(), "assets": assets }),
                exit::OK,
            ))
        }
        Commands::Info { ident, plan } => {
            let c = open_ctx(db_flag, dd_flag)?;
            if let Some(p) = plan {
                let ps = db::get_plan_row(&c.conn, p)?;
                let ops = db::list_operations(&c.conn, None, Some(p), 500)?;
                return Ok((json!({ "plan": ps, "operations": ops }), exit::OK));
            }
            let ident = ident.as_ref().ok_or_else(|| {
                DkError::usage("Provide an asset identifier or --plan <id>", json!({}))
            })?;
            let a = db::find_asset_by_ref(&c.conn, ident)?;
            let locs = db::list_locations(&c.conn, &a.id)?;
            let ops = db::list_operations(&c.conn, Some(&a.id), None, 500)?;
            let all_plans = list_plans(&c.conn, None, 500)?;
            let asset_plans: Vec<_> = all_plans
                .into_iter()
                .filter(|p| p.asset_id == a.id)
                .collect();
            Ok((
                json!({
                    "asset": a,
                    "locations": locs,
                    "operations": ops,
                    "plans": asset_plans,
                    "evidence_legend": {
                        "ai_report": "AI/external statement, unverified by DK",
                        "path_observed": "DK observed path exists / metadata",
                        "checksum_verified": "DK verified SHA-256 file hashes",
                        "restore_tested": "DK actually restored and re-verified hashes",
                        "app_launch_verified": "Application launch verified (check evidence_source: dk vs external/ai)",
                    }
                }),
                exit::OK,
            ))
        }
        Commands::History {
            ident,
            plan,
            list_plans: list_all,
            limit,
        } => {
            let c = open_ctx(db_flag, dd_flag)?;
            if *list_all {
                let plans = list_plans(&c.conn, None, *limit)?;
                return Ok((json!({ "plans": plans }), exit::OK));
            }
            let asset_id = match ident {
                Some(id) => Some(db::find_asset_by_ref(&c.conn, id)?.id),
                None => None,
            };
            if asset_id.is_none() && plan.is_none() {
                let ops = db::list_operations(&c.conn, None, None, *limit)?;
                return Ok((json!({ "operations": ops }), exit::OK));
            }
            let ops = db::list_operations(&c.conn, asset_id.as_deref(), plan.as_deref(), *limit)?;
            let plan_info = match &plan {
                Some(pid) => Some(db::get_plan_row(&c.conn, pid)?),
                None => None,
            };
            Ok((
                json!({ "asset_id": asset_id, "plan": plan_info, "operations": ops }),
                exit::OK,
            ))
        }
        Commands::Import {
            registry,
            policy,
            update_existing,
        } => {
            if registry.is_none() && policy.is_none() {
                return Err(DkError::usage(
                    "Provide --registry and/or --policy",
                    json!({}),
                ));
            }
            let mut c = open_ctx(db_flag, dd_flag)?;
            let mut out = json!({});
            if let Some(reg) = registry {
                out["registry"] = importer::import_registry(
                    &mut c.conn,
                    Path::new(reg.as_str()),
                    *update_existing,
                )?;
            }
            if let Some(pol) = policy {
                out["policy"] = policy::import_policy_yaml(&c.conn, Path::new(&pol))?;
            }
            Ok((out, exit::OK))
        }
        Commands::Scan {
            root,
            depth,
            hash,
            asset_type,
            policy,
        } => {
            let mut c = open_ctx(db_flag, dd_flag)?;
            if let Some(pol) = policy {
                policy::import_policy_yaml(&c.conn, Path::new(&pol))?;
            }
            let data = ops::cmd_scan(
                &mut c.conn,
                Path::new(root.as_str()),
                *depth,
                *hash,
                asset_type,
            )?;
            Ok((data, exit::OK))
        }
        Commands::Audit {
            scope,
            strict,
            policy,
        } => {
            let c = open_ctx(db_flag, dd_flag)?;
            if let Some(pol) = policy {
                policy::import_policy_yaml(&c.conn, Path::new(&pol))?;
            }
            let cfg = db::load_config(&c.paths.data_dir)?;
            ops::cmd_audit(&c.conn, &cfg, scope, *strict)
        }
        Commands::Record {
            asset,
            action,
            result,
            evidence_level,
            evidence_source,
            new_path,
            status,
            note,
            external_ref,
        } => {
            let mut c = open_ctx(db_flag, dd_flag)?;
            let data = ops::cmd_record(
                &mut c.conn,
                asset,
                action,
                result,
                *evidence_level,
                *evidence_source,
                new_path.as_deref(),
                status.as_deref(),
                note.as_deref(),
                external_ref.as_deref(),
            )?;
            Ok((data, exit::OK))
        }
        Commands::Export {
            format,
            out,
            status,
        } => {
            let c = open_ctx(db_flag, dd_flag)?;
            let mut protected_sources = importer::find_imported_source_paths(&c.conn)?;
            protected_sources.push(PathBuf::from(r"E:\00_Management\registry.json"));
            protected_sources.push(PathBuf::from(r"E:\00_Management\policy.yaml"));

            let content: Vec<u8> = match format.as_str() {
                "json" => {
                    let assets =
                        db::list_assets(&c.conn, status.as_deref(), None, None, true, 100_000, 0)?;
                    let mut detailed = Vec::new();
                    for a in assets {
                        let locs = db::list_locations(&c.conn, &a.id)?;
                        detailed.push(json!({ "asset": a, "locations": locs }));
                    }
                    serde_json::to_vec_pretty(&json!({
                        "schema": "deskkeeper-export-v1",
                        "schema_version": db::SCHEMA_VERSION,
                        "exported_at": db::now_rfc3339(),
                        "assets": detailed,
                    }))?
                }
                "registry-json" => {
                    let v = importer::export_registry_json(&c.conn, status.as_deref())?;
                    serde_json::to_vec_pretty(&v)?
                }
                "csv" => {
                    let assets =
                        db::list_assets(&c.conn, status.as_deref(), None, None, true, 100_000, 0)?;
                    let mut s = String::from(
                        "id,external_id,name,type,status,current_path,volume_serial,evidence_level,evidence_source\n",
                    );
                    for a in assets {
                        let esc = |v: String| format!("\"{}\"", v.replace('"', "\"\""));
                        s.push_str(&format!(
                            "{},{},{},{},{},{},{},{},{}\n",
                            esc(a.id),
                            esc(a.external_id.unwrap_or_default()),
                            esc(a.name),
                            esc(a.asset_type),
                            esc(a.status),
                            esc(a.current_path.unwrap_or_default()),
                            a.volume_serial.map(|v| v.to_string()).unwrap_or_default(),
                            esc(a.evidence_level),
                            esc(a.evidence_source),
                        ));
                    }
                    s.into_bytes()
                }
                other => {
                    return Err(DkError::usage(
                        format!(
                            "Unknown export format '{other}' (use json, registry-json, or csv)"
                        ),
                        json!({}),
                    ))
                }
            };

            if let Some(out_path) = out {
                let meta = importer::write_export_file(
                    Path::new(&out_path),
                    &content,
                    &protected_sources,
                )?;
                Ok((json!({ "format": format, "written": meta }), exit::OK))
            } else if format == "csv" {
                Ok((
                    json!({ "csv": String::from_utf8_lossy(&content).to_string() }),
                    exit::OK,
                ))
            } else {
                let val: Value = serde_json::from_slice(&content)?;
                Ok((val, exit::OK))
            }
        }
        Commands::Move {
            asset,
            to,
            to_dir,
            scope,
            backup_root,
        } => {
            let mut c = open_ctx(db_flag, dd_flag)?;
            let data = migration::plan_move(
                &mut c.conn,
                &c.paths,
                asset,
                to.as_deref(),
                to_dir.as_deref(),
                scope,
                backup_root.as_deref(),
            )?;
            Ok((data, exit::OK))
        }
        Commands::Apply {
            plan,
            confirm,
            authorize,
            approval_note,
            plan_file,
        } => {
            let mut c = open_ctx(db_flag, dd_flag)?;
            let data = migration::apply_plan(
                &mut c.conn,
                &c.paths,
                plan,
                confirm,
                authorize.as_deref(),
                approval_note.as_deref(),
                plan_file.as_deref(),
            )?;
            Ok((data, exit::OK))
        }
        Commands::Verify {
            plan,
            asset,
            finalize,
            confirm,
            authorize,
        } => {
            let mut c = open_ctx(db_flag, dd_flag)?;
            match (plan, asset) {
                (Some(p), None) => {
                    let data = migration::verify_plan(
                        &mut c.conn,
                        &c.paths,
                        p.as_str(),
                        *finalize,
                        confirm.as_deref(),
                        authorize.as_deref(),
                    )?;
                    Ok((data, exit::OK))
                }
                (None, Some(a)) => {
                    if *finalize {
                        return Err(DkError::usage(
                            "--finalize only applies with --plan",
                            json!({}),
                        ));
                    }
                    let data = migration::verify_asset(&mut c.conn, a)?;
                    Ok((data, exit::OK))
                }
                _ => Err(DkError::usage(
                    "Specify exactly one of --plan <id> or --asset <id>",
                    json!({}),
                )),
            }
        }
        Commands::Recover {
            plan,
            confirm,
            authorize,
        } => {
            let mut c = open_ctx(db_flag, dd_flag)?;
            let data = migration::recover_plan(
                &mut c.conn,
                &c.paths,
                plan.as_str(),
                confirm.as_str(),
                authorize.as_deref(),
            )?;
            Ok((data, exit::OK))
        }
    }
}
