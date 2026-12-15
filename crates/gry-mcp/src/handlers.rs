//! MCP tool handlers: argument validation and dispatch to domain services.

use crate::tools::ToolProfile;
use gry_core::config::Config;
use gry_index::jobs::JobManager;
use gry_index::pipeline::{read_job_status, IndexRequest, Indexer};
use gry_query::adr::{manage_adr, AdrRequest};
use gry_query::architecture::{get_architecture, ArchitectureRequest};
use gry_query::compare::compare_graphs;
use gry_query::context::{get_task_context, ContextRequest};
use gry_query::coverage::{check_index_coverage, index_status};
use gry_query::cypher::{query_graph, QueryRequest};
use gry_query::impact::{detect_changes, DetectChangesRequest};
use gry_query::schema::get_graph_schema;
use gry_query::search::{
    get_code_snippet, get_file_outline, search_code, search_graph, GraphSearchRequest,
    OutlineRequest, SearchCodeRequest, SnippetRequest,
};
use gry_query::trace::{trace_path, TraceRequest};
use gry_query::traces::{ingest_traces, IngestRequest};
use gry_store::Store;
use parking_lot::Mutex;
use serde_json::{json, Map, Value};

pub struct Ctx<'a> {
    pub config: &'a Config,
    pub jobs: &'a JobManager,
    pub last_project: &'a Mutex<Option<String>>,
    pub roots: &'a [String],
    pub profile: ToolProfile,
}

impl<'a> Ctx<'a> {
    fn store(&self) -> gry_core::GryResult<Store> {
        Store::open(&self.config.db_path)
    }

    fn project(&self, args: &Map<String, Value>) -> gry_core::GryResult<String> {
        let store = self.store()?;
        if let Some(project) = args.get("project").and_then(Value::as_str) {
            if !project.is_empty() {
                if store.project(project)?.is_some() {
                    return Ok(project.to_string());
                }
                // Accept an indexed root (or any descendant directory) as an
                // explicit project value. Agents frequently know the workspace
                // path but not the project name; rejecting the path while the
                // name works produces a needless round trip.
                if let Ok(Some(record)) = store.project_by_root(project) {
                    return Ok(record.name);
                }
                let path = std::path::Path::new(project);
                let canonical = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
                if canonical != path {
                    if let Ok(Some(record)) = store.project_by_root(&canonical.to_string_lossy()) {
                        return Ok(record.name);
                    }
                }
                let containing = store.projects_containing_path(path)?;
                if let Some(first) = containing.first() {
                    let depth = std::path::Path::new(&first.root_path).components().count();
                    let tied: Vec<_> = containing
                        .iter()
                        .filter(|candidate| {
                            std::path::Path::new(&candidate.root_path)
                                .components()
                                .count()
                                == depth
                        })
                        .collect();
                    if tied.len() == 1 {
                        return Ok(first.name.clone());
                    }
                    let names = tied
                        .iter()
                        .map(|candidate| candidate.name.clone())
                        .collect::<Vec<_>>()
                        .join(", ");
                    return Err(project_resolution_error(
                        &store,
                        &format!(
                            "project path {project} matches multiple indexed projects: {names}; pass project=<name>"
                        ),
                        Some(path),
                    ));
                }
                return Err(project_resolution_error(
                    &store,
                    &format!("project not found or not indexed: {project}"),
                    None,
                ));
            }
        }
        // A remembered project is only reused while it still exists. A project
        // deleted or renamed mid-session must not make every later call fail
        // with a misleading "project is required" error.
        if let Some(project) = self.last_project.lock().clone() {
            if store.project(&project)?.is_some() {
                return Ok(project);
            }
        }
        for root in self.roots {
            if let Ok(Some(record)) = store.project_by_root(root) {
                return Ok(record.name);
            }
            let canonical = std::path::Path::new(root)
                .canonicalize()
                .unwrap_or_else(|_| std::path::PathBuf::from(root));
            if let Ok(Some(record)) = store.project_by_root(&canonical.to_string_lossy()) {
                return Ok(record.name);
            }
        }
        if let Ok(cwd) = std::env::current_dir() {
            if let Ok(Some(record)) = store.project_by_root(&cwd.to_string_lossy()) {
                return Ok(record.name);
            }
            let containing = store.projects_containing_path(&cwd)?;
            // Only a unique, deepest root is deterministic. Two projects that
            // share the same root are ambiguous, so report both instead of
            // choosing one arbitrarily.
            if let Some(first) = containing.first() {
                let depth = std::path::Path::new(&first.root_path).components().count();
                let tied: Vec<_> = containing
                    .iter()
                    .filter(|project| {
                        std::path::Path::new(&project.root_path)
                            .components()
                            .count()
                            == depth
                    })
                    .collect();
                if tied.len() == 1 {
                    return Ok(first.name.clone());
                }
                let names = tied
                    .iter()
                    .map(|project| project.name.clone())
                    .collect::<Vec<_>>()
                    .join(", ");
                return Err(gry_core::GryError::invalid(format!(
                    "multiple indexed projects share the workspace root {}: {names}; pass project explicitly",
                    cwd.display()
                )));
            }
        }
        let projects = store.projects()?;
        if projects.len() == 1 {
            return Ok(projects[0].name.clone());
        }
        Err(project_resolution_error(
            &store,
            "project is required and this workspace does not match an indexed project",
            std::env::current_dir().ok().as_deref(),
        ))
    }

    fn remember(&self, project: &str) {
        *self.last_project.lock() = Some(project.to_string());
    }
}

/// Build an actionable project-resolution error. Agents recover from a missing
/// project only if the error names the alternatives and the exact next step;
/// an opaque "project is required" costs another round trip (or aborts the
/// task). The list is bounded so the message cannot grow without limit.
fn project_resolution_error(
    store: &Store,
    context: &str,
    cwd: Option<&std::path::Path>,
) -> gry_core::GryError {
    let mut message = String::from(context);
    if let Some(cwd) = cwd {
        message.push_str(&format!(". Current workspace: {}", cwd.display()));
    }
    match store.projects() {
        Ok(projects) if !projects.is_empty() => {
            let mut rows = Vec::new();
            for project in projects.iter().take(10) {
                let root = std::path::Path::new(&project.root_path);
                let availability = if root.is_dir() { "" } else { ", root missing" };
                rows.push(format!(
                    "{} ({}{})",
                    project.name, project.root_path, availability
                ));
            }
            message.push_str(&format!(
                ". Indexed projects: {}{}. Pass project=<name>, or index this workspace with index_repository using repo_path set to the workspace root.",
                rows.join("; "),
                if projects.len() > 10 { "; …" } else { "" }
            ));
        }
        Ok(_) => {
            message.push_str(
                ". No projects are indexed. Call index_repository with repo_path set to the workspace root.",
            );
        }
        Err(error) => {
            message.push_str(&format!(". Could not list indexed projects: {error}"));
        }
    }
    gry_core::GryError::invalid(message)
}

fn s(args: &Map<String, Value>, key: &str) -> Option<String> {
    args.get(key)
        .and_then(Value::as_str)
        .filter(|v| !v.is_empty())
        .map(str::to_string)
}

fn required_s(args: &Map<String, Value>, key: &str) -> gry_core::GryResult<String> {
    s(args, key)
        .ok_or_else(|| gry_core::GryError::invalid(format!("missing required argument: {key}")))
}

fn b(args: &Map<String, Value>, key: &str) -> bool {
    args.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn i(args: &Map<String, Value>, key: &str, default: i64) -> i64 {
    args.get(key).and_then(Value::as_i64).unwrap_or(default)
}

fn u(args: &Map<String, Value>, key: &str, default: usize) -> usize {
    args.get(key)
        .and_then(Value::as_u64)
        .map(|v| v as usize)
        .unwrap_or(default)
}

fn arr_strings(args: &Map<String, Value>, key: &str) -> Vec<String> {
    args.get(key)
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn format(args: &Map<String, Value>) -> String {
    s(args, "format").unwrap_or_else(|| "tree".to_string())
}

fn max_tokens(args: &Map<String, Value>, default: usize) -> usize {
    u(args, "max_output_tokens", default)
}

pub fn dispatch(
    ctx: &Ctx<'_>,
    name: &str,
    args: &Map<String, Value>,
) -> gry_core::GryResult<(Value, String, usize)> {
    match name {
        "index_repository" => index_repository(ctx, args),
        "list_projects" => list_projects(ctx, args),
        "delete_project" => delete_project(ctx, args),
        "index_status" => index_status_tool(ctx, args),
        "check_index_coverage" => coverage_tool(ctx, args),
        "search_graph" => search_graph_tool(ctx, args),
        "query_graph" => query_graph_tool(ctx, args),
        "trace_path" | "trace_call_path" => trace_tool(ctx, args),
        "get_code_snippet" => snippet_tool(ctx, args),
        "get_file_outline" => outline_tool(ctx, args),
        "get_graph_schema" => schema_tool(ctx, args),
        "compare_graphs" => compare_tool(ctx, args),
        "get_architecture" => architecture_tool(ctx, args),
        "search_code" => search_code_tool(ctx, args),
        "get_task_context" => context_tool(ctx, args),
        "detect_changes" => changes_tool(ctx, args),
        "manage_adr" => adr_tool(ctx, args),
        "ingest_traces" => traces_tool(ctx, args),
        other => Err(gry_core::GryError::invalid(format!(
            "unknown tool: {other}"
        ))),
    }
}

fn index_repository(
    ctx: &Ctx<'_>,
    args: &Map<String, Value>,
) -> gry_core::GryResult<(Value, String, usize)> {
    let repo_path = s(args, "repo_path");
    let requested_name = s(args, "name");
    if b(args, "status") {
        let project = if let Some(name) = &requested_name {
            name.clone()
        } else if let Some(repo) = &repo_path {
            let root = ctx.config.resolve_index_root(repo)?;
            let store = ctx.store()?;
            store
                .project_by_root(&root.to_string_lossy())?
                .map(|p| p.name)
                .unwrap_or_else(|| {
                    gry_core::fqn::project_name_from_path(root.to_string_lossy().as_ref())
                })
        } else {
            return Err(gry_core::GryError::invalid(
                "repo_path or name is required for status",
            ));
        };
        if let Some(status) = ctx.jobs.status(&project) {
            return Ok((serde_json::to_value(status)?, format(args), 0));
        }
        // The job manager is in-process. After an MCP restart (or when another
        // gry process owns the job) the persisted status is the only evidence.
        // Never replace a queued/running job with a synthetic "succeeded" from
        // the previous project generation: that would report stale data as a
        // completed index.
        if let Some(mut persisted) = read_job_status(ctx.config, &project) {
            if persisted
                .get("state")
                .and_then(Value::as_str)
                .is_some_and(|state| matches!(state, "queued" | "running" | "cancelling"))
            {
                persisted["stale_status"] = Value::Bool(true);
                persisted["note"] = Value::String(
                    "This job status was written by another gry process or before a restart. If that process is gone, re-run index_repository; the current graph still reflects the previous generation.".to_string(),
                );
            }
            return Ok((persisted, format(args), 0));
        }
        let store = ctx.store()?;
        let record = store
            .project(&project)?
            .ok_or_else(|| gry_core::GryError::ProjectNotFound(project.clone()))?;
        let value = json!({
            "project": project,
            "state": "succeeded",
            "started_at": record.indexed_at,
            "finished_at": record.indexed_at,
            "error": Value::Null,
            "generation": record.generation,
            "files": record.file_count,
            "nodes": store.counts(&project)?.0,
            "edges": store.counts(&project)?.1,
        });
        return Ok((value, format(args), 0));
    }
    let repo_path = repo_path.ok_or_else(|| gry_core::GryError::invalid("missing repo_path"))?;
    let mode = s(args, "mode").unwrap_or_else(|| "full".to_string());
    if !matches!(
        mode.as_str(),
        "full" | "moderate" | "fast" | "cross-repo-intelligence"
    ) {
        return Err(gry_core::GryError::invalid(format!(
            "invalid mode: {mode} (use full, moderate, fast, cross-repo-intelligence)"
        )));
    }
    let request = IndexRequest {
        repo_path,
        mode,
        name: requested_name,
        persistence: b(args, "persistence"),
        doc_candidates: args.get("doc_candidates").and_then(Value::as_bool),
        target_projects: arr_strings(args, "target_projects"),
    };
    if b(args, "async") {
        let status = ctx.jobs.start(ctx.config.clone(), request)?;
        ctx.remember(&status.project);
        return Ok((serde_json::to_value(status)?, format(args), 0));
    }
    let indexer = Indexer::new(ctx.config.clone());
    let report = indexer.index(&request)?;
    ctx.remember(&report.project);
    Ok((
        serde_json::to_value(&report)?,
        format(args),
        max_tokens(args, 3200),
    ))
}

fn list_projects(
    ctx: &Ctx<'_>,
    args: &Map<String, Value>,
) -> gry_core::GryResult<(Value, String, usize)> {
    let store = ctx.store()?;
    let stats = s(args, "detail").as_deref() == Some("stats") || b(args, "include_details");
    let limit = u(args, "limit", 50).clamp(1, 500);
    let offset = u(args, "offset", 0);
    let (projects, total) = store.list_projects(limit, offset, stats)?;
    let value = json!({
        "projects": projects,
        "total": total,
        "limit": limit,
        "offset": offset,
        "has_more": offset + limit < total as usize,
        "next_offset": if offset + limit < total as usize { Some(offset + limit) } else { None },
    });
    Ok((value, format(args), 0))
}

fn delete_project(
    ctx: &Ctx<'_>,
    args: &Map<String, Value>,
) -> gry_core::GryResult<(Value, String, usize)> {
    // Destructive operations must never fall back to a workspace default.
    let project = s(args, "project").ok_or_else(|| {
        gry_core::GryError::invalid(
            "missing required argument: project (deletion never defaults to the workspace project)",
        )
    })?;
    let mut store = ctx.store()?;
    if store.delete_project(&project)? {
        if ctx.last_project.lock().as_deref() == Some(&project) {
            *ctx.last_project.lock() = None;
        }
        Ok((
            json!({"project": project, "status": "deleted"}),
            format(args),
            0,
        ))
    } else {
        Err(gry_core::GryError::ProjectNotFound(project))
    }
}

fn index_status_tool(
    ctx: &Ctx<'_>,
    args: &Map<String, Value>,
) -> gry_core::GryResult<(Value, String, usize)> {
    let project = ctx.project(args)?;
    let store = ctx.store()?;
    let verbose = b(args, "verbose");
    let diagnostics = s(args, "diagnostics").unwrap_or_else(|| "none".to_string());
    let value = index_status(&store, &project, verbose, &diagnostics)?;
    Ok((value, format(args), 0))
}

fn coverage_tool(
    ctx: &Ctx<'_>,
    args: &Map<String, Value>,
) -> gry_core::GryResult<(Value, String, usize)> {
    let project = ctx.project(args)?;
    let store = ctx.store()?;
    let value = check_index_coverage(
        &store,
        &project,
        &arr_strings(args, "paths"),
        &arr_strings(args, "scopes"),
        u(args, "path_limit", 20).clamp(1, 128),
        u(args, "path_offset", 0),
        u(args, "scope_limit", 20).clamp(1, 1000),
        u(args, "scope_offset", 0),
        &s(args, "diagnostics").unwrap_or_else(|| "none".to_string()),
    )?;
    Ok((value, format(args), 0))
}

fn search_graph_tool(
    ctx: &Ctx<'_>,
    args: &Map<String, Value>,
) -> gry_core::GryResult<(Value, String, usize)> {
    let project = ctx.project(args)?;
    ctx.remember(&project);
    let store = ctx.store()?;
    let detail_ids = s(args, "detail").as_deref() == Some("ids");
    let req = GraphSearchRequest {
        project,
        query: s(args, "query"),
        label: s(args, "label"),
        name_pattern: s(args, "name_pattern"),
        qn_pattern: s(args, "qn_pattern"),
        file_pattern: s(args, "file_pattern"),
        relationship: s(args, "relationship"),
        min_degree: args.get("min_degree").and_then(Value::as_i64),
        max_degree: args.get("max_degree").and_then(Value::as_i64),
        exclude_entry_points: b(args, "exclude_entry_points"),
        include_connected: b(args, "include_connected"),
        kind: s(args, "kind"),
        namespace: s(args, "namespace"),
        semantic_query: match args.get("semantic_query") {
            None => None,
            Some(Value::Array(items)) => Some(
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect(),
            ),
            Some(_) => {
                return Err(gry_core::GryError::invalid(
                    "semantic_query must be an array of keyword strings",
                ))
            }
        },
        semantic_limit: u(args, "semantic_limit", 50).min(500),
        semantic_offset: u(args, "semantic_offset", 0).min(99_998),
        limit: u(args, "limit", 50).clamp(1, 500),
        offset: u(args, "offset", 0),
        fields: arr_strings(args, "fields"),
        detail_ids,
    };
    let value = search_graph(&store, &req)?;
    Ok((value, format(args), max_tokens(args, 3200)))
}

fn query_graph_tool(
    ctx: &Ctx<'_>,
    args: &Map<String, Value>,
) -> gry_core::GryResult<(Value, String, usize)> {
    let project = ctx.project(args)?;
    ctx.remember(&project);
    let store = ctx.store()?;
    let max_rows = if i(args, "max_rows", 200) == 0 {
        99_998
    } else {
        i(args, "max_rows", 200).clamp(1, 99_998) as usize
    };
    let req = QueryRequest {
        project,
        query: required_s(args, "query")?,
        max_rows,
        offset: u(args, "offset", 0),
        cursor: s(args, "cursor"),
        graph: s(args, "graph").unwrap_or_else(|| "code".to_string()),
    };
    let value = query_graph(&store, &req)?;
    Ok((value, format(args), max_tokens(args, 3200)))
}

fn trace_tool(
    ctx: &Ctx<'_>,
    args: &Map<String, Value>,
) -> gry_core::GryResult<(Value, String, usize)> {
    let project = ctx.project(args)?;
    ctx.remember(&project);
    let store = ctx.store()?;
    let req = TraceRequest {
        project,
        function_name: required_s(args, "function_name")?,
        direction: s(args, "direction").unwrap_or_else(|| "both".to_string()),
        depth: u(args, "depth", 3).clamp(1, 15),
        limit: u(args, "limit", 100).clamp(1, 5000),
        mode: s(args, "mode").unwrap_or_else(|| "calls".to_string()),
        parameter_name: s(args, "parameter_name"),
        edge_types: arr_strings(args, "edge_types"),
        risk_labels: b(args, "risk_labels"),
        include_tests: b(args, "include_tests"),
        include_evidence: b(args, "include_evidence"),
        cursor: s(args, "cursor"),
    };
    let value = trace_path(&store, &req)?;
    Ok((value, format(args), max_tokens(args, 3200)))
}

fn snippet_tool(
    ctx: &Ctx<'_>,
    args: &Map<String, Value>,
) -> gry_core::GryResult<(Value, String, usize)> {
    let project = ctx.project(args)?;
    let store = ctx.store()?;
    let req = SnippetRequest {
        project,
        qualified_name: required_s(args, "qualified_name")?,
        include_neighbors: b(args, "include_neighbors"),
        source_mode: s(args, "source_mode").unwrap_or_else(|| "auto".to_string()),
        member_limit: u(args, "member_limit", 50).clamp(1, 500),
        member_offset: u(args, "member_offset", 0),
        start_line: args
            .get("start_line")
            .and_then(Value::as_i64)
            .map(|v| v as i32),
        max_lines: args
            .get("max_lines")
            .and_then(Value::as_u64)
            .map(|v| v as usize),
    };
    let value = get_code_snippet(&store, &req)?;
    Ok((value, format(args), max_tokens(args, 2500)))
}

fn outline_tool(
    ctx: &Ctx<'_>,
    args: &Map<String, Value>,
) -> gry_core::GryResult<(Value, String, usize)> {
    let project = ctx.project(args)?;
    let store = ctx.store()?;
    let req = OutlineRequest {
        project,
        file_path: required_s(args, "file_path")?,
        labels: arr_strings(args, "labels"),
        limit: u(args, "limit", 100).clamp(1, 200),
        offset: u(args, "offset", 0),
    };
    let value = get_file_outline(&store, &req)?;
    Ok((value, format(args), 0))
}

fn schema_tool(
    ctx: &Ctx<'_>,
    args: &Map<String, Value>,
) -> gry_core::GryResult<(Value, String, usize)> {
    let project = ctx.project(args)?;
    let store = ctx.store()?;
    let value = get_graph_schema(
        &store,
        &project,
        &s(args, "diagnostics").unwrap_or_else(|| "none".to_string()),
        u(args, "limit", 50).clamp(1, 500),
        u(args, "offset", 0),
    )?;
    Ok((value, format(args), max_tokens(args, 3200)))
}

fn compare_tool(
    ctx: &Ctx<'_>,
    args: &Map<String, Value>,
) -> gry_core::GryResult<(Value, String, usize)> {
    let store = ctx.store()?;
    let value = compare_graphs(
        &store,
        &required_s(args, "base_project")?,
        &required_s(args, "target_project")?,
        u(args, "limit", 200).clamp(1, 1000),
        u(args, "scan_limit", 2_000_000).clamp(1, 10_000_000),
    )?;
    Ok((value, format(args), max_tokens(args, 3200)))
}

fn architecture_tool(
    ctx: &Ctx<'_>,
    args: &Map<String, Value>,
) -> gry_core::GryResult<(Value, String, usize)> {
    let project = ctx.project(args)?;
    let store = ctx.store()?;
    let aspects = arr_strings(args, "aspects");
    let req = ArchitectureRequest {
        project,
        path: s(args, "path"),
        aspects,
        expected_generation: s(args, "expected_generation"),
    };
    let value = get_architecture(&store, &req)?;
    // Architecture reports are naturally larger than symbol queries, and the
    // default aspect set already exceeds the 3200-token budget on mid-sized
    // repositories. Keep a workable default and let callers raise it.
    Ok((value, format(args), max_tokens(args, 8000)))
}

fn search_code_tool(
    ctx: &Ctx<'_>,
    args: &Map<String, Value>,
) -> gry_core::GryResult<(Value, String, usize)> {
    let project = ctx.project(args)?;
    let store = ctx.store()?;
    let pattern = match (s(args, "pattern"), s(args, "query")) {
        (Some(pattern), Some(query)) if pattern != query => {
            return Err(gry_core::GryError::invalid(
                "pattern and its alias query were both supplied with different values; pass exactly one",
            ))
        }
        (Some(pattern), _) => pattern,
        (None, Some(query)) => query,
        (None, None) => {
            return Err(gry_core::GryError::invalid(
                "missing required argument: pattern (alias: query). Pass the literal or regular expression to search for.",
            ))
        }
    };
    let req = SearchCodeRequest {
        project,
        pattern,
        file_pattern: s(args, "file_pattern"),
        path_filter: s(args, "path_filter"),
        mode: s(args, "mode").unwrap_or_else(|| "compact".to_string()),
        context: u(args, "context", 0).min(200),
        regex: b(args, "regex"),
        debug: b(args, "debug"),
        result_limit: u(args, "result_limit", u(args, "limit", 10)).clamp(1, 500),
        result_offset: u(args, "result_offset", 0),
        raw_limit: u(args, "raw_limit", 5).min(100),
        raw_offset: u(args, "raw_offset", 0),
        directory_limit: u(args, "directory_limit", 20).min(64),
        directory_offset: u(args, "directory_offset", 0),
        match_limit: u(args, "match_limit", 8).clamp(1, 500),
        source_max_lines: u(args, "source_max_lines", 20).clamp(1, 200),
        cursor: s(args, "cursor"),
    };
    let value = search_code(&store, &req)?;
    Ok((value, format(args), max_tokens(args, 3200)))
}

fn context_tool(
    ctx: &Ctx<'_>,
    args: &Map<String, Value>,
) -> gry_core::GryResult<(Value, String, usize)> {
    let project = ctx.project(args)?;
    ctx.remember(&project);
    let store = ctx.store()?;
    let req = ContextRequest {
        project,
        task: s(args, "task"),
        targets: arr_strings(args, "targets"),
        profile: s(args, "profile").unwrap_or_else(|| "context".to_string()),
        depth: u(args, "depth", 2).clamp(1, 5),
        max_nodes: u(args, "max_nodes", 40).clamp(1, 120),
        max_tokens: max_tokens(args, 3200).clamp(128, 1_000_000),
        include: arr_strings(args, "include"),
        expected_generation: s(args, "expected_generation"),
        changed_paths: arr_strings(args, "changed_paths"),
        timeout_ms: u(args, "timeout_ms", 3000).clamp(1, 30_000) as u64,
        task_id: None,
        stage: None,
        include_source: b(args, "include_source"),
    };
    let value = get_task_context(&store, &req)?;
    Ok((value, format(args), max_tokens(args, 3200)))
}

fn changes_tool(
    ctx: &Ctx<'_>,
    args: &Map<String, Value>,
) -> gry_core::GryResult<(Value, String, usize)> {
    let project = ctx.project(args)?;
    let store = ctx.store()?;
    let req = DetectChangesRequest {
        project,
        scope: s(args, "scope").unwrap_or_else(|| "impact".to_string()),
        direction: s(args, "direction").unwrap_or_else(|| "inbound".to_string()),
        depth: u(args, "depth", 2),
        edge_types: arr_strings(args, "edge_types"),
        fixpoint: b(args, "fixpoint"),
        via: b(args, "via"),
        seeds: b(args, "seeds"),
        seed_filter: s(args, "seed_filter").unwrap_or_else(|| "all".to_string()),
        base_branch: s(args, "base_branch"),
        since: s(args, "since"),
        limit: u(args, "limit", 200).min(5000),
        impact_offset: u(args, "impact_offset", 0),
        changed_limit: u(args, "changed_limit", 20).min(5000),
        changed_offset: u(args, "changed_offset", 0),
        module_limit: u(args, "module_limit", 20).min(256),
        module_offset: u(args, "module_offset", 0),
        seed_limit: u(args, "seed_limit", 50).min(1000),
        seed_offset: u(args, "seed_offset", 0),
        config_path: s(args, "config_path"),
    };
    let value = detect_changes(&store, &req)?;
    Ok((value, format(args), max_tokens(args, 3200)))
}

fn adr_tool(
    ctx: &Ctx<'_>,
    args: &Map<String, Value>,
) -> gry_core::GryResult<(Value, String, usize)> {
    let project = required_s(args, "project")?;
    let store = ctx.store()?;
    store.require_project(&project)?;
    let updates = args
        .get("section_updates")
        .and_then(Value::as_object)
        .cloned();
    let req = AdrRequest {
        project,
        mode: s(args, "mode").unwrap_or_else(|| "outline".to_string()),
        content: args
            .get("content")
            .and_then(Value::as_str)
            .map(str::to_string),
        section_updates: updates,
        section_limit: u(args, "section_limit", 50).clamp(1, 500),
        section_offset: u(args, "section_offset", 0),
    };
    let value = manage_adr(&store, &req)?;
    Ok((value, format(args), 0))
}

fn traces_tool(
    ctx: &Ctx<'_>,
    args: &Map<String, Value>,
) -> gry_core::GryResult<(Value, String, usize)> {
    let project = required_s(args, "project")?;
    let store = ctx.store()?;
    store.require_project(&project)?;
    let traces = args
        .get("traces")
        .and_then(Value::as_array)
        .cloned()
        .ok_or_else(|| gry_core::GryError::invalid("missing required argument: traces"))?;
    let value = ingest_traces(
        &store,
        &IngestRequest {
            project,
            label: s(args, "label"),
            traces,
        },
    )?;
    Ok((value, format(args), 0))
}

/// Reads an MCP resource URI into its JSON value.
pub fn read_resource(ctx: &Ctx<'_>, uri: &str) -> gry_core::GryResult<Value> {
    if uri == "gry://projects" {
        let store = ctx.store()?;
        let limit = 50usize;
        let (projects, total) = store.list_projects(limit, 0, false)?;
        let has_more = limit < total as usize;
        return Ok(json!({
            "projects": projects,
            "total": total,
            "limit": limit,
            "offset": 0,
            "has_more": has_more,
            "next_offset": if has_more { Some(limit) } else { None },
        }));
    }
    let rest = uri
        .strip_prefix("gry://projects/")
        .ok_or_else(|| gry_core::GryError::invalid(format!("unknown resource: {uri}")))?;
    let (project_segment, kind) = rest
        .rsplit_once('/')
        .ok_or_else(|| gry_core::GryError::invalid(format!("unknown resource: {uri}")))?;
    if project_segment.is_empty() || kind.is_empty() {
        return Err(gry_core::GryError::invalid(format!(
            "unknown resource: {uri}"
        )));
    }
    let args = Map::from_iter([(
        "project".to_string(),
        Value::String(crate::server::percent_decode(project_segment)),
    )]);
    let project = ctx.project(&args)?;
    let store = ctx.store()?;
    match kind {
        "status" => index_status(&store, &project, false, "none"),
        "schema" => get_graph_schema(&store, &project, "none", 50, 0),
        _ => Err(gry_core::GryError::invalid(format!(
            "unknown resource: {uri}"
        ))),
    }
}
