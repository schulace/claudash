//! The MCP side: tool definitions (names, descriptions, parameter schemas)
//! and the glue from rmcp to [`crate::answers`].

use crate::ApiHandle;
use crate::answers::{self, Answer, Ctx, Fail};
use crate::format::Links;
use axum::http::request::Parts;
use jiff::Timestamp;
use jiff::tz::TimeZone;
use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::tool::Extension;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, ContentBlock, Implementation, ServerCapabilities, ServerConfig};
use rmcp::{ErrorData, ServerHandler, schemars, tool, tool_handler, tool_router};
use serde::Deserialize;
use std::sync::Arc;

const INSTRUCTIONS: &str = "claudash is the user's dashboard for coding agents and the programs they run \
(training runs, builds, benchmarks, Claude Code sessions). Each tool answers one question in one call \
with a short readable answer and a link. Always pass your current working directory as `cwd` so answers \
are about this project. Read-only tools: dashboard_url, needs_attention, project_status, progress, \
run_status, recent_logs, metric_history, locks. Tools that change state: archive_run, dismiss_run, clear_runs.";

/// Scope only.
#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
pub struct ScopeArgs {
  /// Your current working directory (absolute path). Always pass it: it selects "this project".
  #[serde(default)]
  pub cwd: Option<String>,
  /// Optional: a project id, name or label, or a path, instead of `cwd`.
  #[serde(default)]
  pub project: Option<String>,
}

#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
pub struct DashboardUrlArgs {
  /// Your current working directory (absolute path). Always pass it: it selects "this project".
  #[serde(default)]
  pub cwd: Option<String>,
  /// Optional: a project id, name or label, or a path, instead of `cwd`.
  #[serde(default)]
  pub project: Option<String>,
  /// Optional: a run (`source/run` ref, or words from its title) to link to instead of the project.
  #[serde(default)]
  pub run: Option<String>,
  /// Optional page: `overview` (default), `logs`, `resources` or `settings`.
  #[serde(default)]
  pub page: Option<String>,
}

#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
pub struct ProgressArgs {
  /// Your current working directory (absolute path). Always pass it: it selects "this project".
  #[serde(default)]
  pub cwd: Option<String>,
  /// Optional: a project id, name or label, or a path, instead of `cwd`.
  #[serde(default)]
  pub project: Option<String>,
  /// Optional: one run (`source/run` ref, or words from its title, e.g. "training"). Default: all active runs.
  #[serde(default)]
  pub run: Option<String>,
}

#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
pub struct RunStatusArgs {
  /// Your current working directory (absolute path). Always pass it: it selects "this project".
  #[serde(default)]
  pub cwd: Option<String>,
  /// Optional: a project id, name or label, or a path, instead of `cwd`.
  #[serde(default)]
  pub project: Option<String>,
  /// The run: an exact `source/run` ref (e.g. `train-seg/seg-23a`) or words from its title / name. Default: the run that most needs attention, else the latest.
  #[serde(default)]
  pub run: Option<String>,
  /// Same as `run` (fuzzy search on title, ref or source).
  #[serde(default)]
  pub search: Option<String>,
}

#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
pub struct RecentLogsArgs {
  /// Your current working directory (absolute path). Always pass it: it selects "this project".
  #[serde(default)]
  pub cwd: Option<String>,
  /// Optional: a project id, name or label, or a path, instead of `cwd`.
  #[serde(default)]
  pub project: Option<String>,
  /// Optional: only this run and its children (`source/run` ref or words from its title).
  #[serde(default)]
  pub run: Option<String>,
  /// Optional minimum level: `trace`, `debug`, `info`, `warn` or `error`.
  #[serde(default)]
  pub min_level: Option<String>,
  /// Optional case-insensitive text the message must contain.
  #[serde(default)]
  pub text: Option<String>,
  /// How many of the newest lines (default 30, max 200).
  #[serde(default)]
  pub limit: Option<u32>,
}

#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
pub struct MetricHistoryArgs {
  /// The run: an exact `source/run` ref or words from its title.
  pub run: String,
  /// Series names; `*` globs work (`loss*`, `gpu.*.util`). Empty: the run's main series.
  #[serde(default)]
  pub names: Vec<String>,
  /// Optional time window back from now, e.g. `30m`, `2h`, `1d`. Default: the whole run.
  #[serde(default)]
  pub window: Option<String>,
  /// Optional: also return up to this many evenly spaced points per series (max 50).
  #[serde(default)]
  pub points: Option<u32>,
  /// Your current working directory (absolute path), to find the run in this project.
  #[serde(default)]
  pub cwd: Option<String>,
  /// Optional: a project id, name or label, instead of `cwd`.
  #[serde(default)]
  pub project: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ArchiveRunArgs {
  /// The run: an exact `source/run` ref, or words from its title (must match one run unambiguously).
  pub run: String,
  /// true (default) archives; false brings it back.
  #[serde(default)]
  pub archived: Option<bool>,
  /// Your current working directory (absolute path), to find the run in this project.
  #[serde(default)]
  pub cwd: Option<String>,
  /// Optional: a project id, name or label, instead of `cwd`.
  #[serde(default)]
  pub project: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct DismissRunArgs {
  /// The run: an exact `source/run` ref, or words from its title (must match one run unambiguously).
  pub run: String,
  /// What you did about it (fixed, re-ran as …, no longer needed), shown on its run page.
  #[serde(default)]
  pub note: Option<String>,
  /// true (default) takes it out of "needs you"; false brings it back.
  #[serde(default)]
  pub dismissed: Option<bool>,
  /// Your current working directory (absolute path), to find the run in this project.
  #[serde(default)]
  pub cwd: Option<String>,
  /// Optional: a project id, name or label, instead of `cwd`.
  #[serde(default)]
  pub project: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ClearRunsArgs {
  /// Which statuses to clear, e.g. ["error", "lost"]. Any of: error, lost, silent, idle, needs_input, done. Required.
  pub status: Vec<String>,
  /// Optional: only runs that have been in that status for longer than this, e.g. "2h", "1d".
  #[serde(default)]
  pub older_than: Option<String>,
  /// true (default): only runs in the user's "needs you" (what needs_attention lists). false: every run with those statuses, including old ones already dismissed.
  #[serde(default)]
  pub only_needs_you: Option<bool>,
  /// true: change nothing, list what would be cleared. Default false.
  #[serde(default)]
  pub dry_run: Option<bool>,
  /// true (default) archives; false brings back archived runs with those statuses (undo).
  #[serde(default)]
  pub archived: Option<bool>,
  /// Optional: your current working directory, to clear only this project's runs. Omit both `cwd` and `project` for every project (what "clear all the errors" means).
  #[serde(default)]
  pub cwd: Option<String>,
  /// Optional: a project id, name or label, instead of `cwd`.
  #[serde(default)]
  pub project: Option<String>,
}

/// Base URL for links: `public_url`, else the request's `Host` (with
/// `X-Forwarded-Proto` / `X-Forwarded-Host` if a proxy set them).
pub fn base_url(public: Option<String>, parts: Option<&Parts>) -> String {
  if let Some(u) = public.filter(|u| !u.trim().is_empty()) {
    return u.trim().trim_end_matches('/').to_owned();
  }
  let header = |name: &str| {
    parts.and_then(|p| p.headers.get(name)).and_then(|v| v.to_str().ok()).map(|s| s.split(',').next().unwrap_or(s).trim().to_owned())
  };
  let host = header("x-forwarded-host")
    .or_else(|| header("host"))
    .or_else(|| parts.and_then(|p| p.uri.authority()).map(|a| a.to_string()))
    .unwrap_or_else(|| "localhost:7700".to_owned());
  let scheme = header("x-forwarded-proto").unwrap_or_else(|| "http".to_owned());
  format!("{scheme}://{host}")
}

fn result(r: Result<Answer, Fail>) -> CallToolResult {
  match r {
    Ok(a) => {
      let mut out = CallToolResult::success(vec![ContentBlock::text(a.text)]);
      out.structured_content = Some(a.data);
      out
    }
    Err(e) => CallToolResult::error(vec![ContentBlock::text(e)]),
  }
}

fn opt(s: &Option<String>) -> Option<&str> {
  s.as_deref()
}

#[derive(Clone)]
pub struct ClaudashMcp {
  api: Arc<dyn ApiHandle>,
  tool_router: ToolRouter<Self>,
}

#[tool_router]
impl ClaudashMcp {
  pub fn new(api: Arc<dyn ApiHandle>) -> Self {
    Self { api, tool_router: Self::tool_router() }
  }

  fn ctx(&self, parts: &Parts) -> Ctx<'_> {
    Ctx {
      api: self.api.as_ref(),
      links: Links::new(&base_url(self.api.public_url(), Some(parts))),
      now: Timestamp::now(),
      tz: TimeZone::system(),
      link_hosts: self.api.link_hosts(),
    }
  }

  #[tool(
    description = "Link to the claudash dashboard: this project's overview, one run's page, or the logs / resources pages. Use for \"pull up the dashboard\". Always pass your current working directory as `cwd`.",
    annotations(read_only_hint = true, open_world_hint = false)
  )]
  async fn dashboard_url(
    &self,
    Extension(parts): Extension<Parts>,
    Parameters(a): Parameters<DashboardUrlArgs>,
  ) -> Result<CallToolResult, ErrorData> {
    Ok(result(answers::dashboard_url(&self.ctx(&parts), opt(&a.cwd), opt(&a.project), opt(&a.run), opt(&a.page)).await))
  }

  #[tool(
    description = "Everything waiting on the user, grouped by status: needs input, idle (agent turn done), error, lost, silent; each group oldest first with how long it has been like that, the oldest failures called out, links for agents waiting on the user. Use for \"what needs me?\", \"what's idle?\", \"what needs input?\", \"what errored a while ago?\". Pass your current working directory as `cwd` for this project only; omit both `cwd` and `project` for everything.",
    annotations(read_only_hint = true, open_world_hint = false)
  )]
  async fn needs_attention(
    &self,
    Extension(parts): Extension<Parts>,
    Parameters(a): Parameters<ScopeArgs>,
  ) -> Result<CallToolResult, ErrorData> {
    Ok(result(answers::needs_attention(&self.ctx(&parts), opt(&a.cwd), opt(&a.project)).await))
  }

  #[tool(
    description = "Status of this project: run counts, then one line per active run with status, progress, ETA, main metric and resource use. Always pass your current working directory as `cwd`.",
    annotations(read_only_hint = true, open_world_hint = false)
  )]
  async fn project_status(
    &self,
    Extension(parts): Extension<Parts>,
    Parameters(a): Parameters<ScopeArgs>,
  ) -> Result<CallToolResult, ErrorData> {
    Ok(result(answers::project_status(&self.ctx(&parts), opt(&a.cwd), opt(&a.project)).await))
  }

  #[tool(
    description = "Progress bars with ETA (± spread and finish time) for active runs, e.g. training epochs or an agent's todo list. Use for \"how far along is training?\". Always pass your current working directory as `cwd`; `run` narrows to one run.",
    annotations(read_only_hint = true, open_world_hint = false)
  )]
  async fn progress(
    &self,
    Extension(parts): Extension<Parts>,
    Parameters(a): Parameters<ProgressArgs>,
  ) -> Result<CallToolResult, ErrorData> {
    Ok(result(answers::progress(&self.ctx(&parts), opt(&a.cwd), opt(&a.project), opt(&a.run)).await))
  }

  #[tool(
    description = "One run in detail: status and reason, owner chain, children, progress, key metrics with trends, CPU/memory/GPU, locks held or waited for, recent warnings, and a link. `run` is a `source/run` ref or words from its title. Always pass your current working directory as `cwd`.",
    annotations(read_only_hint = true, open_world_hint = false)
  )]
  async fn run_status(
    &self,
    Extension(parts): Extension<Parts>,
    Parameters(a): Parameters<RunStatusArgs>,
  ) -> Result<CallToolResult, ErrorData> {
    let q = a.run.as_deref().or(a.search.as_deref());
    Ok(result(answers::run_status(&self.ctx(&parts), opt(&a.cwd), opt(&a.project), q).await))
  }

  #[tool(
    description = "The newest log lines (default 30, max 200), oldest first, across this project or one run and its children, optionally filtered by minimum level and text. Always pass your current working directory as `cwd`.",
    annotations(read_only_hint = true, open_world_hint = false)
  )]
  async fn recent_logs(
    &self,
    Extension(parts): Extension<Parts>,
    Parameters(a): Parameters<RecentLogsArgs>,
  ) -> Result<CallToolResult, ErrorData> {
    let ctx = self.ctx(&parts);
    Ok(result(answers::recent_logs(&ctx, opt(&a.cwd), opt(&a.project), opt(&a.run), opt(&a.min_level), opt(&a.text), a.limit).await))
  }

  #[tool(
    description = "History of a run's series (e.g. loss): first, last, min, max and trend per series over a window, optionally with up to 50 points. Pass your current working directory as `cwd` so `run` can be found by name.",
    annotations(read_only_hint = true, open_world_hint = false)
  )]
  async fn metric_history(
    &self,
    Extension(parts): Extension<Parts>,
    Parameters(a): Parameters<MetricHistoryArgs>,
  ) -> Result<CallToolResult, ErrorData> {
    let ctx = self.ctx(&parts);
    Ok(result(answers::metric_history(&ctx, opt(&a.cwd), opt(&a.project), &a.run, &a.names, opt(&a.window), a.points).await))
  }

  #[tool(
    description = "Lockable resources (e.g. gpu0): who holds each, in which mode and for how long, and who is queued.",
    annotations(read_only_hint = true, open_world_hint = false)
  )]
  async fn locks(&self, Extension(parts): Extension<Parts>) -> Result<CallToolResult, ErrorData> {
    Ok(result(answers::locks(&self.ctx(&parts)).await))
  }

  #[tool(
    description = "CHANGES STATE: archive a run (hide it from the overview and \"needs you\"; data is kept and it can be undone with archived=false). Only when the user asked. Pass your current working directory as `cwd` so the run can be found by name.",
    annotations(read_only_hint = false, destructive_hint = false, idempotent_hint = true, open_world_hint = false)
  )]
  async fn archive_run(
    &self,
    Extension(parts): Extension<Parts>,
    Parameters(a): Parameters<ArchiveRunArgs>,
  ) -> Result<CallToolResult, ErrorData> {
    let ctx = self.ctx(&parts);
    Ok(result(answers::archive_run(&ctx, opt(&a.cwd), opt(&a.project), &a.run, a.archived.unwrap_or(true)).await))
  }

  #[tool(
    description = "CHANGES STATE: archive every run with the given statuses in one go, e.g. status [\"error\", \"lost\"] for \"clear all the error and lost jobs\" (gone from the overview and \"needs you\"; data kept; archived: false undoes it). By default only runs in \"needs you\"; optional older_than and project. dry_run: true lists what would go without changing anything. Only when the user asked. Omit `cwd` and `project` for every project.",
    annotations(read_only_hint = false, destructive_hint = false, idempotent_hint = true, open_world_hint = false)
  )]
  async fn clear_runs(
    &self,
    Extension(parts): Extension<Parts>,
    Parameters(a): Parameters<ClearRunsArgs>,
  ) -> Result<CallToolResult, ErrorData> {
    let ctx = self.ctx(&parts);
    Ok(result(
      answers::clear_runs(
        &ctx,
        opt(&a.cwd),
        opt(&a.project),
        &a.status,
        opt(&a.older_than),
        a.only_needs_you.unwrap_or(true),
        a.dry_run.unwrap_or(false),
        a.archived.unwrap_or(true),
      )
      .await,
    ))
  }

  #[tool(
    description = "CHANGES STATE: take a job you started out of the user's \"needs you\" once you have dealt with it (fixed it, re-ran it, it is no longer needed, or it turned out fine), with a note saying what you did. It comes back if its status changes. Don't dismiss what the user still has to decide. Pass your current working directory as `cwd` so the run can be found by name.",
    annotations(read_only_hint = false, destructive_hint = false, idempotent_hint = true, open_world_hint = false)
  )]
  async fn dismiss_run(
    &self,
    Extension(parts): Extension<Parts>,
    Parameters(a): Parameters<DismissRunArgs>,
  ) -> Result<CallToolResult, ErrorData> {
    let ctx = self.ctx(&parts);
    Ok(result(answers::dismiss_run(&ctx, opt(&a.cwd), opt(&a.project), &a.run, opt(&a.note), a.dismissed.unwrap_or(true)).await))
  }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for ClaudashMcp {
  fn get_info(&self) -> ServerConfig {
    ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
      .with_server_info(Implementation::new("claudash", env!("CARGO_PKG_VERSION")).with_title("claudash dashboard"))
      .with_instructions(INSTRUCTIONS)
  }
}
