use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::json;

use crate::app::AppContext;
use crate::app::config::{
    ConfigDiagnosticLevel, EffectiveConfig, GlobalConfig, ProjectConfig, RegisteredProjectPrefs,
};
use crate::app::editor::run_external_editor;
use crate::app::history::{ExecutionCompletion, HistoryQuery, HistoryStore, RetentionPolicy};
use crate::app::paths::display_compact_path;
use crate::app::projects::{ProjectRegistry, ProjectStatus};
use crate::cli::{
    ConfigCommand, HistoryCommand, HistoryListArgs, HistoryPruneArgs, ProjectAddArgs,
    ProjectCommand, ProjectRenameArgs,
};
use crate::error::NuntioError;

fn write_line(w: &mut impl Write, text: &str) -> Result<(), NuntioError> {
    writeln!(w, "{text}").map_err(|e| NuntioError::Output(e.to_string()))
}

pub fn run_project_command(
    ctx: &AppContext,
    cmd: ProjectCommand,
    out: &mut impl Write,
) -> Result<(), NuntioError> {
    match cmd {
        ProjectCommand::List { json: as_json } => {
            let registry = ctx.load_registry()?;
            let ordered = registry.list_ordered();
            if as_json {
                let items: Vec<serde_json::Value> = ordered
                    .iter()
                    .map(|(alias, entry)| {
                        json!({
                            "alias": alias,
                            "id": entry.id,
                            "name": entry.name,
                            "path": entry.path,
                            "default_environment": entry.default_environment,
                            "favorite": entry.favorite,
                            "status": entry.status(),
                            "last_opened_at": entry.last_opened_at,
                        })
                    })
                    .collect();
                let rendered = serde_json::to_string_pretty(&items)
                    .map_err(|e| NuntioError::Output(e.to_string()))?;
                return write_line(out, &rendered);
            }
            if ordered.is_empty() {
                return write_line(
                    out,
                    "No registered projects. Add one with `nuntio project add <alias> <path>`.",
                );
            }
            for (alias, entry) in ordered {
                let status = match entry.status() {
                    ProjectStatus::Available => "ok",
                    ProjectStatus::Missing => "MISSING",
                    ProjectStatus::InvalidPath => "INVALID",
                };
                let fav = if entry.favorite { "*" } else { " " };
                let env = entry
                    .default_environment
                    .as_deref()
                    .unwrap_or(&ctx.global_config.general.default_environment);
                write_line(
                    out,
                    &format!(
                        "{fav} {alias}\t{}\t{env}\t{status}\t{}",
                        entry.name,
                        display_compact_path(Path::new(&entry.path))
                    ),
                )?;
            }
            Ok(())
        }
        ProjectCommand::Add(ProjectAddArgs {
            alias,
            path,
            name,
            env,
        }) => {
            let mut registry = ctx.load_registry()?;
            let entry = registry.add(&alias, &path, name, env)?.clone();
            registry.save(&ctx.paths)?;
            write_line(
                out,
                &format!(
                    "Registered project '{alias}' ({}) -> {} [id: {}]",
                    entry.name,
                    display_compact_path(Path::new(&entry.path)),
                    entry.id
                ),
            )
        }
        ProjectCommand::Show {
            alias,
            json: as_json,
        } => {
            let registry = ctx.load_registry()?;
            let entry = registry.get(&alias).ok_or_else(|| {
                NuntioError::InvalidArgument(format!("project '{alias}' is not registered"))
            })?;
            let status = entry.status();
            let proj_cfg = if status == ProjectStatus::Available {
                let p = entry.resolved_path();
                let root = if p.is_file() {
                    p.parent().map(Path::to_path_buf).unwrap_or(p)
                } else {
                    p
                };
                ProjectConfig::load_from_root(&root).ok().flatten()
            } else {
                None
            };

            if as_json {
                let payload = json!({
                    "alias": alias,
                    "id": entry.id,
                    "name": entry.name,
                    "path": entry.path,
                    "status": status,
                    "default_environment": entry.default_environment,
                    "favorite": entry.favorite,
                    "last_opened_at": entry.last_opened_at,
                    "last_environment": entry.last_environment,
                    "project_config": proj_cfg.as_ref().and_then(|c| c.source_path.as_ref()),
                });
                let rendered = serde_json::to_string_pretty(&payload)
                    .map_err(|e| NuntioError::Output(e.to_string()))?;
                return write_line(out, &rendered);
            }

            write_line(out, &format!("Alias:       {alias}"))?;
            write_line(out, &format!("ID:          {}", entry.id))?;
            write_line(out, &format!("Name:        {}", entry.name))?;
            write_line(out, &format!("Path:        {}", entry.path))?;
            write_line(out, &format!("Status:      {status:?}"))?;
            write_line(
                out,
                &format!(
                    "Default env: {}",
                    entry.default_environment.as_deref().unwrap_or("(inherit)")
                ),
            )?;
            write_line(out, &format!("Favorite:    {}", entry.favorite))?;
            if let Some(cfg) = proj_cfg
                && let Some(src) = cfg.source_path
            {
                write_line(out, &format!("nuntio.toml: {}", src.display()))?;
            }
            Ok(())
        }
        ProjectCommand::Rename(ProjectRenameArgs { alias, to, name }) => {
            if to.is_none() && name.is_none() {
                return Err(NuntioError::InvalidArgument(
                    "specify --to <new-alias> and/or --name <display-name>".to_string(),
                ));
            }
            let mut registry = ctx.load_registry()?;
            let new_alias = registry.rename(&alias, to.as_deref(), name)?;
            let entry = registry.get(&new_alias).unwrap().clone();
            registry.save(&ctx.paths)?;
            write_line(
                out,
                &format!(
                    "Updated project '{alias}' -> '{new_alias}' ({}) [id preserved: {}]",
                    entry.name, entry.id
                ),
            )
        }
        ProjectCommand::SetPath { alias, path } => {
            let mut registry = ctx.load_registry()?;
            registry.update_path(&alias, &path)?;
            let entry = registry.get(&alias).unwrap().clone();
            registry.save(&ctx.paths)?;
            write_line(
                out,
                &format!(
                    "Updated path for '{alias}' -> {} [id preserved: {}]",
                    entry.path, entry.id
                ),
            )
        }
        ProjectCommand::Remove { alias } => {
            let mut registry = ctx.load_registry()?;
            let removed = registry.remove(&alias)?;
            registry.save(&ctx.paths)?;
            write_line(
                out,
                &format!(
                    "Removed project registration '{alias}' ({}). Source files on disk were NOT deleted; execution history was preserved.",
                    removed.name
                ),
            )
        }
    }
}

fn resolve_project_root_and_prefs(
    ctx: &AppContext,
    project_arg: Option<&str>,
) -> Result<(Option<PathBuf>, Option<RegisteredProjectPrefs>), NuntioError> {
    let Some(target) = project_arg else {
        return Ok((None, None));
    };
    let registry = ctx.load_registry()?;
    if let Some(entry) = registry.get(target) {
        let p = entry.resolved_path();
        let root = if p.is_file() {
            p.parent().map(Path::to_path_buf).unwrap_or(p)
        } else {
            p
        };
        let prefs = RegisteredProjectPrefs {
            default_environment: entry.default_environment.clone(),
        };
        return Ok((Some(root), Some(prefs)));
    }
    let path = PathBuf::from(target);
    if path.exists() {
        let root = if path.is_file() {
            path.parent().map(Path::to_path_buf).unwrap_or(path)
        } else {
            path
        };
        return Ok((Some(root), None));
    }
    Err(NuntioError::InvalidArgument(format!(
        "project '{target}' is neither a registered alias nor an existing path"
    )))
}

pub fn run_config_command(
    ctx: &AppContext,
    cmd: ConfigCommand,
    out: &mut impl Write,
) -> Result<(), NuntioError> {
    match cmd {
        ConfigCommand::Path => {
            write_line(
                out,
                &format!("config_dir\t{}", ctx.paths.config_dir.display()),
            )?;
            write_line(
                out,
                &format!("config_file\t{}", ctx.paths.config_file().display()),
            )?;
            write_line(
                out,
                &format!("projects_file\t{}", ctx.paths.projects_file().display()),
            )?;
            write_line(
                out,
                &format!(
                    "environments_file\t{}",
                    ctx.paths.environments_file().display()
                ),
            )?;
            write_line(
                out,
                &format!(
                    "keybindings_file\t{}",
                    ctx.paths.keybindings_file().display()
                ),
            )?;
            write_line(
                out,
                &format!("themes_dir\t{}", ctx.paths.themes_dir().display()),
            )?;
            write_line(out, &format!("data_dir\t{}", ctx.paths.data_dir.display()))?;
            write_line(
                out,
                &format!("history_db\t{}", ctx.paths.history_db().display()),
            )?;
            write_line(
                out,
                &format!("state_dir\t{}", ctx.paths.state_dir.display()),
            )?;
            write_line(
                out,
                &format!("session_file\t{}", ctx.paths.session_file().display()),
            )?;
            write_line(
                out,
                &format!("cache_dir\t{}", ctx.paths.cache_dir.display()),
            )
        }
        ConfigCommand::Show {
            project,
            json: as_json,
        } => {
            let (root, prefs) = resolve_project_root_and_prefs(ctx, project.as_deref())?;
            let (eff, proj_cfg) =
                ctx.resolve_effective_config(root.as_deref(), prefs.as_ref(), None, None)?;
            if as_json {
                let rows: Vec<serde_json::Value> = eff
                    .summary_rows()
                    .into_iter()
                    .map(|(k, v, src)| {
                        json!({
                            "key": k,
                            "value": v,
                            "source": src.label(),
                        })
                    })
                    .collect();
                let payload = json!({
                    "config_file": ctx.paths.config_file(),
                    "config_file_present": ctx.global_config_present,
                    "project_config": proj_cfg.and_then(|p| p.source_path),
                    "settings": rows,
                });
                let rendered = serde_json::to_string_pretty(&payload)
                    .map_err(|e| NuntioError::Output(e.to_string()))?;
                return write_line(out, &rendered);
            }

            write_line(
                out,
                &format!(
                    "# Global config: {} ({})",
                    ctx.paths.config_file().display(),
                    if ctx.global_config_present {
                        "loaded"
                    } else {
                        "built-in defaults"
                    }
                ),
            )?;
            if let Some(proj) = proj_cfg
                && let Some(src) = proj.source_path
            {
                write_line(out, &format!("# Project config: {}", src.display()))?;
            }
            for (k, v, src) in eff.summary_rows() {
                write_line(out, &format!("{k}\t{v}\t[{}]", src.label()))?;
            }
            for d in &eff.diagnostics {
                let tag = match d.level {
                    ConfigDiagnosticLevel::Warning => "warning",
                    ConfigDiagnosticLevel::Error => "error",
                };
                write_line(out, &format!("{tag}: {}: {}", d.field, d.message))?;
            }
            Ok(())
        }
        ConfigCommand::Edit => {
            let cfg_file = ctx.paths.config_file();
            if !cfg_file.exists() {
                GlobalConfig::default().save(&ctx.paths)?;
            }
            run_external_editor(ctx.global_config.general.editor.as_deref(), &cfg_file, None)
        }
        ConfigCommand::Check { project } => {
            let (root, prefs) = resolve_project_root_and_prefs(ctx, project.as_deref())?;
            let (eff, proj_cfg) =
                ctx.resolve_effective_config(root.as_deref(), prefs.as_ref(), None, None)?;

            // Also validate projects.toml and environments.toml if present
            let _ = ProjectRegistry::load(&ctx.paths)?;
            let _ = crate::app::environments::GlobalEnvironmentsFile::load(&ctx.paths)?;

            let mut errors = 0usize;
            let mut warnings = 0usize;
            for d in &eff.diagnostics {
                match d.level {
                    ConfigDiagnosticLevel::Error => {
                        errors += 1;
                        write_line(out, &format!("error: {}: {}", d.field, d.message))?;
                    }
                    ConfigDiagnosticLevel::Warning => {
                        warnings += 1;
                        write_line(out, &format!("warning: {}: {}", d.field, d.message))?;
                    }
                }
            }
            if errors > 0 {
                return Err(NuntioError::Config {
                    path: Some(ctx.paths.config_file()),
                    message: format!("configuration check failed with {errors} error(s)"),
                });
            }
            let proj_note = proj_cfg
                .and_then(|p| p.source_path)
                .map(|p| format!(" and {}", p.display()))
                .unwrap_or_default();
            write_line(
                out,
                &format!(
                    "Configuration valid ({}{proj_note}; {warnings} warning(s)).",
                    if ctx.global_config_present {
                        ctx.paths.config_file().display().to_string()
                    } else {
                        "built-in defaults".to_string()
                    }
                ),
            )
        }
    }
}

fn resolve_project_id_filter(
    ctx: &AppContext,
    project_arg: Option<&str>,
) -> Result<Option<String>, NuntioError> {
    let Some(target) = project_arg else {
        return Ok(None);
    };
    let registry = ctx.load_registry()?;
    if let Some(entry) = registry.get(target) {
        return Ok(Some(entry.id.clone()));
    }
    Ok(Some(target.to_string()))
}

pub fn run_history_command(
    ctx: &AppContext,
    cmd: HistoryCommand,
    out: &mut impl Write,
) -> Result<(), NuntioError> {
    match cmd {
        HistoryCommand::List(HistoryListArgs {
            project,
            env,
            method,
            status,
            state,
            search,
            limit,
            offset,
            json: as_json,
        }) => {
            if !ctx.paths.history_db().exists() {
                if as_json {
                    return write_line(out, "[]");
                }
                return write_line(out, "No execution history recorded yet.");
            }
            let store = HistoryStore::open(&ctx.paths)?;
            let project_id = resolve_project_id_filter(ctx, project.as_deref())?;
            let completion_state = match state.as_deref() {
                None => None,
                Some("closed") => Some(ExecutionCompletion::Closed),
                Some("cancelled") => Some(ExecutionCompletion::Cancelled),
                Some("error") => Some(ExecutionCompletion::Error),
                Some("interrupted") => Some(ExecutionCompletion::Interrupted),
                Some("running") => Some(ExecutionCompletion::Running),
                Some(other) => {
                    return Err(NuntioError::InvalidArgument(format!(
                        "invalid completion state '{other}' (expected closed, cancelled, error, interrupted)"
                    )));
                }
            };

            let rows = store.query_executions(&HistoryQuery {
                project_id,
                environment: env,
                method,
                status,
                completion_state,
                search,
                limit,
                offset,
                ..Default::default()
            })?;

            if as_json {
                let rendered = serde_json::to_string_pretty(&rows)
                    .map_err(|e| NuntioError::Output(e.to_string()))?;
                return write_line(out, &rendered);
            }
            if rows.is_empty() {
                return write_line(out, "No matching execution history entries.");
            }

            for rec in rows {
                let short_id = &rec.id[..rec.id.len().min(8)];
                let status_str = rec.display_status();
                let dur = rec
                    .total_ms
                    .map(|m| format!("{m}ms"))
                    .unwrap_or_else(|| "-".to_string());
                write_line(
                    out,
                    &format!(
                        "{short_id}\t{}\t{}\t{}\t{status_str}\t{dur}\t{}\t{}",
                        rec.started_at,
                        rec.environment,
                        rec.method,
                        rec.completion_state.as_str(),
                        rec.sanitized_url
                    ),
                )?;
            }
            Ok(())
        }
        HistoryCommand::Show { id, json: as_json } => {
            if !ctx.paths.history_db().exists() {
                return Err(NuntioError::InvalidArgument(format!(
                    "execution '{id}' not found (history database does not exist)"
                )));
            }
            let store = HistoryStore::open(&ctx.paths)?;
            let Some(detail) = store.get_execution_detail(&id)? else {
                return Err(NuntioError::InvalidArgument(format!(
                    "execution '{id}' not found"
                )));
            };

            if as_json {
                let payload = json!({
                    "record": detail.record,
                    "request_headers": detail.request_headers,
                    "response_headers": detail.response_headers,
                    "request_payload_bytes": detail.request_payload.as_ref().map(Vec::len),
                    "response_payload_bytes": detail.response_payload.as_ref().map(Vec::len),
                });
                let rendered = serde_json::to_string_pretty(&payload)
                    .map_err(|e| NuntioError::Output(e.to_string()))?;
                return write_line(out, &rendered);
            }

            let rec = &detail.record;
            write_line(out, &format!("ID:             {}", rec.id))?;
            write_line(
                out,
                &format!(
                    "Project:        {} ({})",
                    rec.project_name.as_deref().unwrap_or("-"),
                    rec.project_id
                ),
            )?;
            write_line(out, &format!("Source:         {}", rec.source_path))?;
            if let Some(name) = &rec.request_name {
                write_line(out, &format!("Request:        {name}"))?;
            }
            write_line(out, &format!("Protocol:       {}", rec.protocol.as_str()))?;
            write_line(
                out,
                &format!("Endpoint:       {} {}", rec.method, rec.sanitized_url),
            )?;
            write_line(out, &format!("Environment:    {}", rec.environment))?;
            write_line(out, &format!("Transport:      {}", rec.transport))?;
            write_line(out, &format!("Started:        {}", rec.started_at))?;
            if let Some(done) = &rec.completed_at {
                write_line(out, &format!("Completed:      {done}"))?;
            }
            if rec.protocol == crate::protocol::Protocol::Grpc {
                write_line(out, &format!("Status:         {}", rec.display_status()))?;
                if rec.status.is_some() || rec.http_version.is_some() {
                    write_line(
                        out,
                        &format!(
                            "HTTP Transport: {} ({})",
                            rec.status
                                .map(|s| s.to_string())
                                .unwrap_or_else(|| "-".into()),
                            rec.http_version.as_deref().unwrap_or("-")
                        ),
                    )?;
                }
            } else {
                write_line(
                    out,
                    &format!(
                        "Status:         {} ({})",
                        rec.status
                            .map(|s| s.to_string())
                            .unwrap_or_else(|| "-".into()),
                        rec.http_version.as_deref().unwrap_or("-")
                    ),
                )?;
            }
            write_line(
                out,
                &format!("State:          {}", rec.completion_state.as_str()),
            )?;
            write_line(
                out,
                &format!(
                    "Timing:         headers={}ms total={}ms",
                    rec.headers_ms
                        .map(|v| v.to_string())
                        .unwrap_or_else(|| "-".into()),
                    rec.total_ms
                        .map(|v| v.to_string())
                        .unwrap_or_else(|| "-".into()),
                ),
            )?;
            write_line(out, &format!("Received bytes: {}", rec.received_bytes))?;
            write_line(
                out,
                &format!("Request body:   {}", rec.request_body_state.display_label()),
            )?;
            write_line(
                out,
                &format!(
                    "Response body:  {}",
                    rec.response_body_state.display_label()
                ),
            )?;
            if let Some(cat) = &rec.error_category {
                write_line(
                    out,
                    &format!(
                        "Error:          {cat}{}",
                        rec.error_message
                            .as_deref()
                            .map(|m| format!(": {m}"))
                            .unwrap_or_default()
                    ),
                )?;
            }
            if !detail.response_headers.is_empty() {
                write_line(out, "Response headers (sanitized):")?;
                for h in &detail.response_headers {
                    write_line(out, &format!("  {}: {}", h.name, h.value))?;
                }
            }
            Ok(())
        }
        HistoryCommand::Prune(HistoryPruneArgs {
            days,
            max_entries,
            json: as_json,
        }) => {
            if !ctx.paths.history_db().exists() {
                if as_json {
                    return write_line(
                        out,
                        r#"{"deleted_executions":0,"pruned_payloads":0,"removed_orphan_files":0,"freed_bytes":0}"#,
                    );
                }
                return write_line(out, "History database does not exist; nothing to prune.");
            }
            let (eff, _) = ctx.resolve_effective_config(None, None, None, None)?;
            let mut store = HistoryStore::open(&ctx.paths)?;
            let report = store.prune(RetentionPolicy {
                retention_days: days.unwrap_or(eff.retention_days.value),
                max_entries: max_entries.unwrap_or(eff.max_entries.value),
                max_storage_bytes: eff.max_storage_bytes.value,
                max_payload_bytes: eff.max_payload_bytes.value,
            })?;
            if as_json {
                let rendered = serde_json::to_string_pretty(&report)
                    .map_err(|e| NuntioError::Output(e.to_string()))?;
                return write_line(out, &rendered);
            }
            write_line(
                out,
                &format!(
                    "Pruned {} execution(s), {} payload(s), {} orphan file(s) (freed {} bytes).",
                    report.deleted_executions,
                    report.pruned_payloads,
                    report.removed_orphan_files,
                    report.freed_bytes
                ),
            )
        }
        HistoryCommand::Clear { project, yes } => {
            if !yes {
                return Err(NuntioError::InvalidArgument(
                    "refusing to clear execution history without explicit `--yes` confirmation"
                        .to_string(),
                ));
            }
            if !ctx.paths.history_db().exists() {
                return write_line(out, "History database does not exist; nothing to clear.");
            }
            let project_id = resolve_project_id_filter(ctx, project.as_deref())?;
            let mut store = HistoryStore::open(&ctx.paths)?;
            let report = store.clear(project_id.as_deref())?;
            write_line(
                out,
                &format!(
                    "Cleared {} execution record(s) and {} orphan payload file(s) (freed {} bytes). Source files were NOT modified.",
                    report.deleted_executions, report.removed_orphan_files, report.freed_bytes
                ),
            )
        }
    }
}

/// Helper used by `nuntio config check` / tests to produce an `EffectiveConfig` directly.
pub fn effective_global_config(ctx: &AppContext) -> Result<EffectiveConfig, NuntioError> {
    let (eff, _) = ctx.resolve_effective_config(None, None, None, None)?;
    Ok(eff)
}
