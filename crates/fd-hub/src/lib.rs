pub mod addons;
pub mod approval;
pub mod events;
pub mod mesh;
pub mod pairing;
pub mod tool_profile;

pub use tool_profile::ToolProfile;

use axum::{
    extract::{Path, Query, Request, State},
    http::{header, HeaderMap, HeaderName, HeaderValue, StatusCode, Uri},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use events::{handle_sse_events, ConsoleEvent};
use fd_core::{constant_time_eq, redact_secrets, resolve_safe_path, PolicyEngine};
use fd_mcp_proxy::{skills::SkillLoader, upstream::McpAggregator};
use fd_protocol::{core_tool_schemas, JsonRpcRequest, JsonRpcResponse, RiskLevel};
use fd_storage::Storage;
use fd_tools_dev::job::JobManager;
use rust_embed::Embed;
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex as StdMutex,
    },
    time::Instant,
};
use tokio::sync::{broadcast, Mutex as AsyncMutex, OwnedMutexGuard};
use tower_http::cors::{AllowOrigin, Any, CorsLayer};
use uuid::Uuid;

#[derive(Embed)]
#[folder = "../../apps/console/dist"]
struct ConsoleAssets;

/// Role-scoped authentication tokens for least-privilege isolation across Hub planes.
///
/// - `admin_token`: Full management access to `/api/*` (approvals, node invoke/broadcast, jobs)
///   and `/mcp`.
/// - `mcp_token`: AI client access to `/mcp` and `/mcp/{token}` only (cannot call `/api/*`
///   management endpoints when split from `admin_token`).
/// - `node_token`: Remote mesh node registration on `/ws/node` only (cannot call `/mcp` or
///   `/api/*` when split from `admin_token` and `mcp_token`).
#[derive(Clone, Debug)]
pub struct AuthTokens {
    pub admin_token: String,
    pub mcp_token: String,
    pub node_token: String,
}

impl AuthTokens {
    /// Legacy single-token mode (backward compatible): all three planes share one token.
    pub fn single(token: impl Into<String>) -> Self {
        let t = token.into();
        Self {
            admin_token: t.clone(),
            mcp_token: t.clone(),
            node_token: t,
        }
    }

    /// Generate a cryptographically random role-prefixed token (256-bit UUIDv4 hex entropy).
    pub fn generate_role_token(prefix: &str) -> String {
        format!(
            "fd_{}_{}{}",
            prefix,
            Uuid::new_v4().simple(),
            Uuid::new_v4().simple()
        )
    }

    /// True if either `node_token` or `mcp_token` is separated from `admin_token`.
    pub fn is_split(&self) -> bool {
        !constant_time_eq(self.node_token.as_bytes(), self.admin_token.as_bytes())
            || !constant_time_eq(self.mcp_token.as_bytes(), self.admin_token.as_bytes())
    }

    /// True if remote nodes cannot authenticate to `/api/*` or `/mcp`.
    pub fn is_node_isolated(&self) -> bool {
        !constant_time_eq(self.node_token.as_bytes(), self.admin_token.as_bytes())
            && !constant_time_eq(self.node_token.as_bytes(), self.mcp_token.as_bytes())
    }

    pub fn verify_admin(&self, candidate: &str) -> bool {
        !self.admin_token.is_empty()
            && constant_time_eq(candidate.as_bytes(), self.admin_token.as_bytes())
    }

    pub fn verify_mcp(&self, candidate: &str) -> bool {
        let mcp_match = !self.mcp_token.is_empty()
            && constant_time_eq(candidate.as_bytes(), self.mcp_token.as_bytes());
        let admin_match = !self.admin_token.is_empty()
            && constant_time_eq(candidate.as_bytes(), self.admin_token.as_bytes());
        mcp_match || admin_match
    }

    pub fn verify_node(&self, candidate: &str) -> bool {
        !self.node_token.is_empty()
            && constant_time_eq(candidate.as_bytes(), self.node_token.as_bytes())
    }
}

/// Hub-wide emergency stop latch (modeled after Freefall's `KillSwitch` + `Esc Esc` stop).
/// When active, all mutating (`L1`/`L2`) tool calls across MCP and Console APIs are blocked,
/// running background jobs are killed, and pending L2 approvals are rejected.
#[derive(Default)]
pub struct KillSwitch {
    active: AtomicBool,
    reason: StdMutex<Option<String>>,
}

impl KillSwitch {
    pub fn is_active(&self) -> bool {
        self.active.load(Ordering::SeqCst)
    }

    pub fn reason(&self) -> Option<String> {
        self.reason.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn trigger(&self, reason: impl Into<String>) {
        let msg = reason.into();
        *self.reason.lock().unwrap_or_else(|e| e.into_inner()) = Some(msg);
        self.active.store(true, Ordering::SeqCst);
    }

    pub fn reset(&self) {
        self.active.store(false, Ordering::SeqCst);
        *self.reason.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

/// Per-node exclusive acting lock for mutating desktop tools (modeled after Freefall's `ActingLock`).
/// Prevents concurrent AI sessions from interleaving clicks, drags, or keystrokes on the same node.
#[derive(Default)]
pub struct DesktopActingLocks {
    locks: StdMutex<HashMap<String, Arc<AsyncMutex<()>>>>,
}

impl DesktopActingLocks {
    pub fn try_acquire(&self, node_id: &str) -> Option<OwnedMutexGuard<()>> {
        let lock = {
            let mut map = self.locks.lock().unwrap_or_else(|e| e.into_inner());
            map.entry(node_id.to_string())
                .or_insert_with(|| Arc::new(AsyncMutex::new(())))
                .clone()
        };
        lock.try_lock_owned().ok()
    }
}

fn is_mutating_desktop_tool(tool: &str, args: &Value) -> bool {
    match tool {
        "desktop_click"
        | "desktop_type"
        | "desktop_press"
        | "desktop_click_at"
        | "desktop_scroll_at"
        | "desktop_drag"
        | "desktop_input_paste"
        | "desktop_batch"
        | "desktop_focus_window"
        | "desktop_close_app" => true,
        "desktop_control" => !matches!(
            args.get("action").and_then(|v| v.as_str()).unwrap_or(""),
            "get"
        ),
        "desktop_window" => !matches!(
            args.get("action").and_then(|v| v.as_str()).unwrap_or(""),
            "list_displays" | "list_surfaces" | "vdd_status"
        ),
        "desktop_notifications" => !matches!(
            args.get("action").and_then(|v| v.as_str()).unwrap_or("list"),
            "list"
        ),
        _ => false,
    }
}

#[derive(Clone)]
pub struct HubState {
    pub workspace_root: PathBuf,
    pub auth: AuthTokens,
    pub storage: Storage,
    pub policy: Arc<PolicyEngine>,
    pub jobs: JobManager,
    pub nodes: mesh::NodeRegistry,
    pub approvals: approval::ApprovalManager,
    pub skills: SkillLoader,
    pub mcp_proxy: McpAggregator,
    pub event_tx: broadcast::Sender<ConsoleEvent>,
    pub vision_gate: Arc<fd_core::vision::FrameChangeGate>,
    pub killswitch: Arc<KillSwitch>,
    pub desktop_locks: Arc<DesktopActingLocks>,
    pub addons: addons::AddonManager,
    pub pairing: pairing::PairingManager,
    pub tool_profile: ToolProfile,
}

fn is_loopback_host(host: &str) -> bool {
    let host = host.trim();
    if host.starts_with('[') {
        host == "[::1]" || host.starts_with("[::1]:")
    } else {
        let bare = host.split(':').next().unwrap_or("");
        matches!(bare, "127.0.0.1" | "localhost")
    }
}

fn is_loopback_origin(origin: &HeaderValue) -> bool {
    let Ok(s) = origin.to_str() else {
        return false;
    };
    let rest = s
        .strip_prefix("http://")
        .or_else(|| s.strip_prefix("https://"));
    match rest {
        Some(authority) => !authority.contains('/') && !authority.contains('@') && is_loopback_host(authority),
        None => false,
    }
}

fn extract_bearer(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|auth| {
            let (scheme, token) = auth.split_once(char::is_whitespace)?;
            scheme
                .eq_ignore_ascii_case("bearer")
                .then_some(token.trim())
        })
}

/// Protect `/api/*` management endpoints:
/// - Always allow requests carrying a valid `admin_token` Bearer token (constant-time verified).
///   `mcp_token` and `node_token` are strictly rejected on `/api/*` when isolated.
/// - Otherwise allow only direct local loopback requests (no `X-Forwarded-For`, loopback `Host`,
///   and absent or loopback `Origin`), keeping the embedded console seamless while
///   blocking cross-origin CSRF, DNS rebinding, and unauthenticated remote/proxied access.
/// Tokenless access is only for a TCP peer on this machine. `Host` and `Origin` are
/// client-controlled, so they are checked on top of the peer address, never instead of it.
fn tokenless_allowed(peer: Option<std::net::SocketAddr>, headers: &axum::http::HeaderMap) -> bool {
    if !peer.is_some_and(|p| p.ip().to_canonical().is_loopback()) {
        return false;
    }
    if headers.contains_key("x-forwarded-for") || headers.contains_key("forwarded") {
        return false;
    }
    if let Some(host) = headers.get(header::HOST).and_then(|v| v.to_str().ok()) {
        if !is_loopback_host(host) {
            return false;
        }
    }
    headers.get(header::ORIGIN).map_or(true, |o| is_loopback_origin(o))
}

async fn require_local_or_bearer(
    State(state): State<HubState>,
    req: Request,
    next: Next,
) -> Result<Response, StatusCode> {
    let bearer_ok = extract_bearer(req.headers())
        .map(|tok| state.auth.verify_admin(tok))
        .unwrap_or(false);
    let peer = req
        .extensions()
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        .map(|c| c.0);
    if bearer_ok || tokenless_allowed(peer, req.headers()) {
        Ok(next.run(req).await)
    } else {
        Err(StatusCode::UNAUTHORIZED)
    }
}

pub fn build_router(state: HubState) -> Router {
    let cors = CorsLayer::new()
        .allow_origin(AllowOrigin::predicate(|origin, _| is_loopback_origin(origin)))
        .allow_methods(Any)
        .allow_headers(Any)
        .expose_headers(Any);

    let desktop_embedded = fd_tools_desktop::is_embedded();
    let exe_path = std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "unknown".to_string());
    let ws_path = state.workspace_root.display().to_string();
    let token_isolation = state.auth.is_split();
    let node_isolated = state.auth.is_node_isolated();

    let api_routes = Router::new()
        .route("/api/events", get(handle_sse_events))
        .route("/api/nodes", get(handle_list_nodes))
        .route("/api/nodes/broadcast", post(handle_broadcast_invoke))
        .route("/api/nodes/{id}/invoke", post(handle_node_invoke))
        .route("/api/nodes/{id}/processes", get(handle_node_processes))
        .route("/api/fleet/sysinfo", get(handle_fleet_sys_info))
        .route("/api/sysinfo", get(handle_sys_info))
        .route("/api/git/diff", get(handle_git_diff))
        .route("/api/policy", get(handle_policy_summary))
        .route("/api/jobs", get(handle_list_jobs))
        .route("/api/jobs/{id}/kill", post(handle_kill_job))
        .route("/api/approvals", get(approval::handle_list_approvals))
        .route("/api/approvals/{id}/decide", post(approval::handle_decide_approval))
        .route("/api/approvals/trusted-nodes", get(approval::handle_list_trusted_nodes))
        .route("/api/approvals/trusted-nodes/{id}", post(approval::handle_set_node_trust))
        .route(
            "/api/emergency-stop",
            get(handle_get_emergency_stop).post(handle_trigger_emergency_stop),
        )
        .route("/api/emergency-stop/reset", post(handle_reset_emergency_stop))
        .route("/api/addons", get(addons::handle_list_addons))
        .route("/api/addons/{id}/install", post(addons::handle_install_addon))
        .route("/api/addons/{id}/config", post(addons::handle_update_addon_config))
        .route("/api/addons/{id}/start", post(addons::handle_start_addon))
        .route("/api/addons/{id}/stop", post(addons::handle_stop_addon))
        .route("/api/addons/{id}/uninstall", post(addons::handle_uninstall_addon))
        .route("/api/pairing/create", post(pairing::handle_create_pairing))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            require_local_or_bearer,
        ));

    let ks_health = state.killswitch.clone();
    let health_tool_profile = state.tool_profile.as_str();
    Router::new()
        .route(
            "/health",
            get(move || {
                let exe = exe_path.clone();
                let ws = ws_path.clone();
                let ks = ks_health.clone();
                async move {
                    Json(json!({
                        "status": "ok",
                        "version": env!("CARGO_PKG_VERSION"),
                        "desktop_embedded": desktop_embedded,
                        "pid": std::process::id(),
                        "exe_path": exe,
                        "workspace": ws,
                        "token_isolation": token_isolation,
                        "node_isolated": node_isolated,
                        "tool_profile": health_tool_profile,
                        "emergency_stopped": ks.is_active(),
                        "emergency_stop_reason": ks.reason()
                    }))
                }
            }),
        )
        .route(
            "/mcp",
            post(handle_mcp_post)
                .get(handle_mcp_get)
                .delete(handle_mcp_delete),
        )
        .route(
            "/mcp/{token}",
            post(handle_mcp_path_post)
                .get(handle_mcp_get)
                .delete(handle_mcp_delete),
        )
        .route("/ws/node", get(mesh::handle_node_ws))
        .route("/api/pairing/claim", post(pairing::handle_claim_pairing))
        .merge(api_routes)
        .fallback(serve_console_asset)
        .layer(cors)
        .with_state(state)
}

async fn handle_list_nodes(State(state): State<HubState>) -> Json<Value> {
    Json(state.nodes.list_nodes().await)
}

#[derive(Deserialize, Default)]
struct EmergencyStopPayload {
    reason: Option<String>,
}

async fn handle_get_emergency_stop(State(state): State<HubState>) -> Json<Value> {
    Json(json!({
        "active": state.killswitch.is_active(),
        "reason": state.killswitch.reason()
    }))
}

async fn handle_trigger_emergency_stop(
    State(state): State<HubState>,
    payload: Option<Json<EmergencyStopPayload>>,
) -> Json<Value> {
    let reason = payload
        .and_then(|p| p.0.reason)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "Emergency stop triggered by operator".to_string());
    state.killswitch.trigger(reason.clone());
    let killed_jobs = state.jobs.kill_all().await;
    let rejected_approvals = state
        .approvals
        .reject_all(&format!("Emergency stop: {}", reason))
        .await;
    let _ = state.event_tx.send(ConsoleEvent::EmergencyStop {
        active: true,
        reason: reason.clone(),
        killed_jobs,
        rejected_approvals,
    });
    Json(json!({
        "ok": true,
        "active": true,
        "reason": reason,
        "killed_jobs": killed_jobs,
        "rejected_approvals": rejected_approvals
    }))
}

async fn handle_reset_emergency_stop(State(state): State<HubState>) -> Json<Value> {
    state.killswitch.reset();
    let _ = state.event_tx.send(ConsoleEvent::EmergencyStop {
        active: false,
        reason: String::new(),
        killed_jobs: 0,
        rejected_approvals: 0,
    });
    Json(json!({ "ok": true, "active": false }))
}

#[derive(Deserialize)]
struct SysInfoQuery {
    node: Option<String>,
    top_processes: Option<usize>,
}

async fn fetch_node_sys_info(state: &HubState, node_id: &str, top_processes: usize) -> Value {
    if node_id == "local" {
        return tokio::task::spawn_blocking(move || fd_tools_ops::collect_sys_info(top_processes))
            .await
            .unwrap_or_else(|e| json!({ "error": e.to_string() }));
    }
    match state
        .nodes
        .invoke_remote(
            node_id,
            "console",
            "ops_sys_info",
            json!({ "top_processes": top_processes }),
        )
        .await
    {
        Ok(v) => {
            if let Some(s) = v.as_str() {
                serde_json::from_str::<Value>(s).unwrap_or_else(|_| json!({ "raw": s }))
            } else {
                v
            }
        }
        Err(e) => json!({ "error": e.to_string() }),
    }
}

async fn handle_sys_info(
    State(state): State<HubState>,
    Query(q): Query<SysInfoQuery>,
) -> Json<Value> {
    let node_id = q.node.as_deref().unwrap_or("local");
    let top = q.top_processes.unwrap_or(5).min(2000);
    Json(fetch_node_sys_info(&state, node_id, top).await)
}

async fn handle_fleet_sys_info(
    State(state): State<HubState>,
    Query(q): Query<SysInfoQuery>,
) -> Json<Value> {
    let top = q.top_processes.unwrap_or(5).min(2000);
    let nodes_val = state.nodes.list_nodes().await;
    let node_ids: Vec<String> = nodes_val
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|n| n.get("id").and_then(|v| v.as_str()).map(str::to_string))
                .collect()
        })
        .unwrap_or_else(|| vec!["local".to_string()]);

    let futs = node_ids.into_iter().map(|nid| {
        let st = state.clone();
        async move {
            let info = fetch_node_sys_info(&st, &nid, top).await;
            (nid, info)
        }
    });
    let results = futures::future::join_all(futs).await;
    let mut map = serde_json::Map::new();
    for (nid, info) in results {
        map.insert(nid, info);
    }
    Json(Value::Object(map))
}

#[derive(Deserialize)]
struct GitDiffQuery {
    #[serde(default)]
    staged: bool,
    node: Option<String>,
}

async fn handle_git_diff(
    State(state): State<HubState>,
    Query(q): Query<GitDiffQuery>,
) -> Json<Value> {
    let node_id = q.node.as_deref().unwrap_or("local");
    let res = if node_id == "local" {
        fd_tools_dev::exec_git_status_diff(&state.workspace_root, &json!({ "staged": q.staged }))
            .await
    } else {
        state
            .nodes
            .invoke_remote(
                node_id,
                "console",
                "git_status_diff",
                json!({ "staged": q.staged }),
            )
            .await
            .map(|v| v.as_str().map(|s| s.to_string()).unwrap_or_else(|| v.to_string()))
    };
    match res {
        Ok(diff) => Json(json!({ "node": node_id, "diff": redact_secrets(&diff) })),
        Err(e) => Json(json!({ "node": node_id, "error": e.to_string() })),
    }
}

#[derive(Deserialize)]
struct ConsoleInvokePayload {
    tool: String,
    #[serde(default)]
    args: Value,
}

#[derive(Deserialize)]
struct ConsoleBroadcastPayload {
    nodes: Vec<String>,
    tool: String,
    #[serde(default)]
    args: Value,
}

const CONSOLE_ALLOWED_TOOLS: &[&str] = &[
    "ops_sys_info",
    "desktop_screenshot",
    "ops_docker_ps",
    "ops_docker_logs",
    "ops_docker_action",
    "pc_window_list",
    "pc_notify",
    "pc_open",
    "pc_clipboard",
    "pc_process_kill",
    "shell_exec",
    "git_status_diff",
];

async fn execute_console_tool_on_node(
    state: &HubState,
    node_id: &str,
    tool: &str,
    args: Value,
) -> Value {
    if !CONSOLE_ALLOWED_TOOLS.contains(&tool) {
        return json!({
            "node": node_id,
            "ok": false,
            "error": format!("Tool '{}' is not permitted from Console API", tool),
            "duration_ms": 0
        });
    }

    let event_id = format!("evt_{}", &Uuid::new_v4().simple().to_string()[..10]);
    let risk = state.policy.evaluate(tool, &args);
    if state.killswitch.is_active() && risk != RiskLevel::L0 {
        let reason = state
            .killswitch
            .reason()
            .unwrap_or_else(|| "Emergency stop active".to_string());
        return json!({
            "node": node_id,
            "ok": false,
            "error": format!("[EMERGENCY STOP ACTIVE] Tool '{}' blocked: {}", tool, reason),
            "duration_ms": 0
        });
    }
    let started = Instant::now();
    let _ = state.event_tx.send(ConsoleEvent::ToolStarted {
        event_id: event_id.clone(),
        session_id: "console".to_string(),
        node_id: node_id.to_string(),
        tool: tool.to_string(),
        risk: format!("{:?}", risk),
    });

    let vis_args = if tool == "desktop_screenshot" { Some(args.clone()) } else { None };
    let exec_res: anyhow::Result<String> = if node_id != "local" {
        state
            .nodes
            .invoke_remote(node_id, "console", tool, args)
            .await
            .map(|v| v.as_str().map(|s| s.to_string()).unwrap_or_else(|| v.to_string()))
    } else {
        match tool {
            "ops_sys_info" => fd_tools_ops::exec_ops_sys_info(&args).await,
            "ops_docker_ps" => fd_tools_ops::exec_ops_docker_ps(&args).await,
            "ops_docker_logs" => fd_tools_ops::exec_ops_docker_logs(&args).await,
            "ops_docker_action" => fd_tools_ops::exec_ops_docker_action(&args).await,
            "desktop_screenshot" => fd_tools_desktop::exec_desktop_tool("desktop_screenshot", &args).await,
            "pc_window_list" => fd_tools_ops::exec_pc_window_list().await,
            "pc_notify" => fd_tools_ops::exec_pc_notify(&args).await,
            "pc_open" => fd_tools_ops::exec_pc_open(&args).await,
            "pc_clipboard" => fd_tools_ops::exec_pc_clipboard(&args).await,
            "pc_process_kill" => fd_tools_ops::exec_pc_process_kill(&args).await,
            "git_status_diff" => fd_tools_dev::exec_git_status_diff(&state.workspace_root, &args).await,
            "shell_exec" => {
                let cmd = args["command"].as_str().unwrap_or("");
                let timeout = args.get("timeout_sec").and_then(|v| v.as_u64()).unwrap_or(10).min(20);
                let cwd = match args.get("cwd").and_then(|v| v.as_str()) {
                    Some(sub) => match resolve_safe_path(&state.workspace_root, sub) {
                        Ok(p) => p,
                        Err(e) => {
                            let duration_ms = started.elapsed().as_millis() as u64;
                            return json!({ "node": node_id, "ok": false, "error": e.to_string(), "duration_ms": duration_ms });
                        }
                    },
                    None => state.workspace_root.clone(),
                };
                state.jobs.spawn_and_wait(cmd, &cwd, timeout).await.map(|v| v.to_string())
            }
            _ => Err(anyhow::anyhow!("Unsupported console tool: {}", tool)),
        }
    };

    let duration_ms = started.elapsed().as_millis() as u64;
    let should_redact = matches!(tool, "shell_exec" | "git_status_diff" | "ops_docker_logs");

    match exec_res {
        Ok(raw) => {
            if tool == "desktop_screenshot" {
                let a = vis_args.as_ref();
                let max_edge = a
                    .and_then(|v| v.get("max_edge"))
                    .and_then(|v| v.as_u64())
                    .unwrap_or(480) as u32;
                let jpeg_quality = a
                    .and_then(|v| v.get("jpeg_quality"))
                    .and_then(|v| v.as_u64())
                    .unwrap_or(55) as u8;
                let crop = a.and_then(|v| fd_core::vision::parse_crop_arg(v.get("crop")));
                let grid = a
                    .and_then(|v| v.get("grid"))
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let gate_key = format!("console:{}:desktop_screenshot", node_id);
                let vis_opts = fd_core::vision::VisionOptions {
                    max_edge,
                    quality: jpeg_quality,
                    crop,
                    grid,
                    include_base64: true,
                };
                if let Some(vis) = fd_core::vision::extract_and_compress_mcp_image_with_options(
                    &raw,
                    &state.vision_gate,
                    &gate_key,
                    node_id,
                    vis_opts,
                ) {
                    let _ = state.event_tx.send(ConsoleEvent::ToolFinished {
                        event_id,
                        session_id: "console".to_string(),
                        tool: tool.to_string(),
                        ok: true,
                        duration_ms,
                        summary: format!(
                            "image/jpeg ({} B b64) on {}",
                            vis.image_base64.len(),
                            node_id
                        ),
                    });
                    let parsed = serde_json::from_str::<Value>(&vis.metadata_json)
                        .unwrap_or_else(|_| json!({ "image_base64": vis.image_base64, "mime_type": vis.mime_type }));
                    return json!({
                        "node": node_id,
                        "ok": true,
                        "result": parsed,
                        "duration_ms": duration_ms
                    });
                }
            }

            let safe = if should_redact { redact_secrets(&raw) } else { raw };
            let _ = state.event_tx.send(ConsoleEvent::ToolFinished {
                event_id,
                session_id: "console".to_string(),
                tool: tool.to_string(),
                ok: true,
                duration_ms,
                summary: safe.chars().take(160).collect(),
            });
            let parsed = serde_json::from_str::<Value>(&safe).unwrap_or(Value::String(safe));
            json!({
                "node": node_id,
                "ok": true,
                "result": parsed,
                "duration_ms": duration_ms
            })
        }
        Err(e) => {
            let err_text = format!("{:#}", e);
            let _ = state.event_tx.send(ConsoleEvent::ToolFinished {
                event_id,
                session_id: "console".to_string(),
                tool: tool.to_string(),
                ok: false,
                duration_ms,
                summary: err_text.chars().take(200).collect(),
            });
            json!({
                "node": node_id,
                "ok": false,
                "error": err_text,
                "duration_ms": duration_ms
            })
        }
    }
}

fn parse_ps_lines(raw: &str, is_android: bool) -> Vec<Value> {
    let mut procs: Vec<(u32, String, f64, f64)> = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let cols: Vec<&str> = trimmed.split_whitespace().collect();
        if cols.len() < 4 {
            continue;
        }
        let Ok(pid) = cols[0].parse::<u32>() else {
            continue;
        };
        if is_android {
            // ps -A -o PID,RSS,%CPU,NAME
            let rss_kb = cols[1].parse::<f64>().unwrap_or(0.0);
            let cpu_pct = cols[2].parse::<f64>().unwrap_or(0.0);
            let name = cols[3..].join(" ");
            let mem_mb = (rss_kb / 1024.0 * 10.0).round() / 10.0;
            procs.push((pid, name, (cpu_pct * 10.0).round() / 10.0, mem_mb));
        } else {
            // ps -eo pid=,%cpu=,rss=,comm=
            let cpu_pct = cols[1].parse::<f64>().unwrap_or(0.0);
            let rss_kb = cols[2].parse::<f64>().unwrap_or(0.0);
            let name = cols[3..].join(" ");
            let mem_mb = (rss_kb / 1024.0 * 10.0).round() / 10.0;
            procs.push((pid, name, (cpu_pct * 10.0).round() / 10.0, mem_mb));
        }
    }
    procs.sort_by(|a, b| {
        b.3.partial_cmp(&a.3)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| b.2.partial_cmp(&a.2).unwrap_or(std::cmp::Ordering::Equal))
    });
    procs
        .into_iter()
        .map(|(pid, name, cpu_pct, mem_mb)| {
            json!({
                "pid": pid,
                "name": name,
                "cpu_pct": cpu_pct,
                "mem_mb": mem_mb,
            })
        })
        .collect()
}

fn extract_shell_stdout(v: &Value) -> String {
    if let Some(s) = v.as_str() {
        if let Ok(obj) = serde_json::from_str::<Value>(s) {
            if let Some(out) = obj.get("output").and_then(|x| x.as_str()) {
                return out
                    .lines()
                    .map(|l| l.strip_prefix("[stdout] ").unwrap_or(l))
                    .filter(|l| !l.starts_with("[stderr] "))
                    .collect::<Vec<_>>()
                    .join("\n");
            }
        }
        return s.to_string();
    }
    if let Some(out) = v.get("output").and_then(|x| x.as_str()) {
        return out
            .lines()
            .map(|l| l.strip_prefix("[stdout] ").unwrap_or(l))
            .filter(|l| !l.starts_with("[stderr] "))
            .collect::<Vec<_>>()
            .join("\n");
    }
    String::new()
}

async fn handle_node_processes(
    State(state): State<HubState>,
    Path(node_id): Path<String>,
) -> Json<Value> {
    if node_id == "local" {
        let data = tokio::task::spawn_blocking(fd_tools_ops::collect_all_processes)
            .await
            .unwrap_or_else(|e| json!({ "error": e.to_string(), "total": 0, "processes": [] }));
        return Json(data);
    }

    // Determine remote node OS
    let nodes_val = state.nodes.list_nodes().await;
    let node_os = nodes_val
        .as_array()
        .and_then(|arr| {
            arr.iter().find(|n| n.get("id").and_then(|v| v.as_str()) == Some(node_id.as_str()))
        })
        .and_then(|n| n.get("os").and_then(|v| v.as_str()))
        .unwrap_or("")
        .to_ascii_lowercase();

    // 1. Try native ops_sys_info(top_processes=0) for upgraded nodes
    if let Ok(v) = state
        .nodes
        .invoke_remote(&node_id, "console", "ops_sys_info", json!({ "top_processes": 0 }))
        .await
    {
        let parsed = if let Some(s) = v.as_str() {
            serde_json::from_str::<Value>(s).unwrap_or(Value::Null)
        } else {
            v
        };
        if let (Some(total), Some(list)) = (
            parsed.get("total_processes").and_then(|x| x.as_u64()),
            parsed.get("top_processes").and_then(|x| x.as_array()),
        ) {
            if !list.is_empty() || total == 0 {
                return Json(json!({
                    "total": total,
                    "processes": list,
                }));
            }
        }
    }

    // 2. Backward-compatible fallback for older remote nodes (e.g. v0.1.32)
    let cmd = if node_os == "windows" {
        "[Console]::OutputEncoding=[System.Text.Encoding]::UTF8; @(Get-Process | Select-Object @{N='pid';E={$_.Id}},@{N='name';E={$_.ProcessName}},@{N='mem_mb';E={[math]::Round($_.WorkingSet64/1MB,1)}},@{N='cpu_pct';E={if($null -ne $_.CPU){[math]::Round($_.CPU,1)}else{0}}}) | ConvertTo-Json -Compress"
    } else if node_os == "android" {
        "ps -A -o PID,RSS,%CPU,NAME"
    } else if node_os == "macos" {
        "ps -eo pid=,%cpu=,rss=,comm="
    } else {
        "ps -eo pid=,%cpu=,rss=,comm= --no-headers"
    };

    match state
        .nodes
        .invoke_remote(
            &node_id,
            "console",
            "shell_exec",
            json!({ "command": cmd, "timeout_sec": 12 }),
        )
        .await
    {
        Ok(v) => {
            let stdout = extract_shell_stdout(&v);
            if node_os == "windows" {
                let trimmed = stdout.trim();
                let mut list: Vec<Value> = match serde_json::from_str::<Value>(trimmed) {
                    Ok(Value::Array(arr)) => arr,
                    Ok(obj @ Value::Object(_)) => vec![obj],
                    _ => Vec::new(),
                };
                list.sort_by(|a, b| {
                    let ma = a.get("mem_mb").and_then(|x| x.as_f64()).unwrap_or(0.0);
                    let mb = b.get("mem_mb").and_then(|x| x.as_f64()).unwrap_or(0.0);
                    mb.partial_cmp(&ma).unwrap_or(std::cmp::Ordering::Equal)
                });
                let total = list.len();
                Json(json!({
                    "total": total,
                    "processes": list,
                    "cpu_unit": "sec",
                }))
            } else {
                let list = parse_ps_lines(&stdout, node_os == "android");
                let total = list.len();
                Json(json!({
                    "total": total,
                    "processes": list,
                }))
            }
        }
        Err(e) => Json(json!({
            "error": e.to_string(),
            "total": 0,
            "processes": [],
        })),
    }
}

async fn handle_node_invoke(
    State(state): State<HubState>,
    Path(node_id): Path<String>,
    Json(payload): Json<ConsoleInvokePayload>,
) -> Json<Value> {
    Json(execute_console_tool_on_node(&state, &node_id, &payload.tool, payload.args).await)
}

async fn handle_broadcast_invoke(
    State(state): State<HubState>,
    Json(payload): Json<ConsoleBroadcastPayload>,
) -> Json<Value> {
    let futs = payload.nodes.into_iter().map(|nid| {
        let st = state.clone();
        let tool = payload.tool.clone();
        let args = payload.args.clone();
        async move { execute_console_tool_on_node(&st, &nid, &tool, args).await }
    });
    let results = futures::future::join_all(futs).await;
    Json(json!({ "results": results }))
}

async fn handle_policy_summary(State(state): State<HubState>) -> Json<Value> {
    Json(state.policy.rules_summary())
}

async fn handle_list_jobs(State(state): State<HubState>) -> Json<Value> {
    Json(state.jobs.list_jobs().await)
}

async fn handle_kill_job(
    State(state): State<HubState>,
    Path(job_id): Path<String>,
) -> Json<Value> {
    match state.jobs.kill(&job_id).await {
        Ok(v) => Json(v),
        Err(e) => Json(json!({ "error": e.to_string() })),
    }
}

async fn serve_console_asset(uri: Uri) -> impl IntoResponse {
    let raw_path = uri.path().trim_start_matches('/');
    let path = if raw_path.is_empty() { "index.html" } else { raw_path };

    if let Some(file) = ConsoleAssets::get(path) {
        let mime = mime_guess::from_path(path).first_or_octet_stream();
        return (
            StatusCode::OK,
            [(header::CONTENT_TYPE, mime.as_ref().to_string())],
            file.data.into_owned(),
        )
            .into_response();
    }

    if let Some(index) = ConsoleAssets::get("index.html") {
        return (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "text/html; charset=utf-8".to_string())],
            index.data.into_owned(),
        )
            .into_response();
    }

    (StatusCode::NOT_FOUND, "Console assets not embedded").into_response()
}

/// MCP Streamable HTTP: GET is optional; return 405 if server-initiated SSE stream is not offered.
async fn handle_mcp_get() -> StatusCode {
    StatusCode::METHOD_NOT_ALLOWED
}

/// MCP Streamable HTTP: DELETE terminates a session cleanly.
async fn handle_mcp_delete() -> StatusCode {
    StatusCode::NO_CONTENT
}

#[derive(Deserialize, Default)]
struct McpQueryParams {
    tool_profile: Option<String>,
}

async fn handle_mcp_post(
    State(state): State<HubState>,
    Query(query): Query<McpQueryParams>,
    headers: HeaderMap,
    Json(req): Json<JsonRpcRequest>,
) -> Response {
    process_mcp_request(state, headers, None, query.tool_profile, req).await
}

async fn handle_mcp_path_post(
    State(state): State<HubState>,
    Path(path_token): Path<String>,
    Query(query): Query<McpQueryParams>,
    headers: HeaderMap,
    Json(req): Json<JsonRpcRequest>,
) -> Response {
    process_mcp_request(state, headers, Some(path_token), query.tool_profile, req).await
}

async fn collect_all_tool_schemas(state: &HubState) -> Vec<Value> {
    let mut tools = core_tool_schemas();
    tools.extend(fd_tools_browser::browser_tool_schemas());
    tools.extend(fd_tools_desktop::desktop_tool_schemas());
    tools.extend(state.mcp_proxy.list_aggregated_tools().await);
    tools
}

async fn process_mcp_request(
    state: HubState,
    headers: HeaderMap,
    path_token: Option<String>,
    query_profile: Option<String>,
    req: JsonRpcRequest,
) -> Response {
    let bearer_ok = extract_bearer(&headers)
        .map(|tok| state.auth.verify_mcp(tok))
        .unwrap_or(false);
    let path_ok = path_token
        .as_deref()
        .map(|t| state.auth.verify_mcp(t))
        .unwrap_or(false);

    if !bearer_ok && !path_ok {
        return StatusCode::UNAUTHORIZED.into_response();
    }

    let session_id = headers
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .unwrap_or_else(|| format!("sess_{}", &Uuid::new_v4().simple().to_string()[..12]));

    let session_header_name = HeaderName::from_static("mcp-session-id");
    let session_header_val =
        HeaderValue::from_str(&session_id).unwrap_or_else(|_| HeaderValue::from_static("default"));

    // MCP Streamable HTTP: JSON-RPC notifications (no `id` or `notifications/*`) must return 202 Accepted.
    if req.method.starts_with("notifications/") || req.id.is_none() {
        return (
            StatusCode::ACCEPTED,
            [(session_header_name, session_header_val)],
        )
            .into_response();
    }

    tracing::info!(session = %session_id, method = %req.method, "MCP request");
    let resp = match req.method.as_str() {
        "initialize" => JsonRpcResponse::ok(
            req.id,
            json!({
                "protocolVersion": "2025-03-26",
                "capabilities": { "tools": { "listChanged": false } },
                "serverInfo": { "name": "PraxLink", "version": env!("CARGO_PKG_VERSION") }
            }),
        ),
        "ping" => JsonRpcResponse::ok(req.id, json!({})),
        "tools/list" => {
            let effective_profile = query_profile
                .as_deref()
                .and_then(ToolProfile::parse)
                .or_else(|| {
                    headers
                        .get("x-praxlink-tool-profile")
                        .and_then(|v| v.to_str().ok())
                        .and_then(ToolProfile::parse)
                })
                .unwrap_or(state.tool_profile);
            let all_tools = collect_all_tool_schemas(&state).await;
            let tools = tool_profile::build_tools_list(all_tools, effective_profile);
            JsonRpcResponse::ok(req.id, json!({ "tools": tools }))
        }
        "tools/call" => dispatch_tool(&state, &session_id, req.id, &req.params).await,
        _ => JsonRpcResponse::err(req.id, -32601, format!("Method not found: {}", req.method)),
    };

    (
        StatusCode::OK,
        [(session_header_name, session_header_val)],
        Json(resp),
    )
        .into_response()
}

async fn dispatch_tool(
    state: &HubState,
    session_id: &str,
    id: Option<Value>,
    params: &Value,
) -> JsonRpcResponse {
    let raw_name = params.get("name").and_then(|v| v.as_str()).unwrap_or("");
    let raw_args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));

    if raw_name == "invoke_tool" {
        let inner_name = raw_args
            .get("name")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or("");
        if inner_name.is_empty() {
            return JsonRpcResponse::ok(
                id,
                json!({
                    "isError": true,
                    "content": [{ "type": "text", "text": "invoke_tool requires a non-empty `name` string" }]
                }),
            );
        }
        if inner_name == "invoke_tool" {
            return JsonRpcResponse::ok(
                id,
                json!({
                    "isError": true,
                    "content": [{ "type": "text", "text": "Recursive `invoke_tool` calls are not permitted" }]
                }),
            );
        }
        let inner_args = match raw_args.get("arguments") {
            None | Some(Value::Null) => json!({}),
            Some(v) if v.is_object() => v.clone(),
            Some(_) => {
                return JsonRpcResponse::ok(
                    id,
                    json!({
                        "isError": true,
                        "content": [{ "type": "text", "text": "invoke_tool `arguments` must be a JSON object" }]
                    }),
                );
            }
        };
        return dispatch_tool_inner(state, session_id, id, inner_name, inner_args).await;
    }

    dispatch_tool_inner(state, session_id, id, raw_name, raw_args).await
}

async fn dispatch_tool_inner(
    state: &HubState,
    session_id: &str,
    id: Option<Value>,
    tool_name: &str,
    args: Value,
) -> JsonRpcResponse {
    let target_node = args.get("node").and_then(|v| v.as_str()).unwrap_or("local");

    let event_id = format!("evt_{}", &Uuid::new_v4().simple().to_string()[..10]);
    let risk = state.policy.evaluate(tool_name, &args);
    let risk_label = format!("{:?}", risk);
    let args_audit = redact_secrets(&serde_json::to_string(&args).unwrap_or_default());
    let started = Instant::now();

    let _ = state.event_tx.send(ConsoleEvent::ToolStarted {
        event_id: event_id.clone(),
        session_id: session_id.to_string(),
        node_id: target_node.to_string(),
        tool: tool_name.to_string(),
        risk: format!("{:?}", risk),
    });

    if state.killswitch.is_active() && risk != RiskLevel::L0 {
        let reason = state
            .killswitch
            .reason()
            .unwrap_or_else(|| "Emergency stop active".to_string());
        let msg = format!(
            "[EMERGENCY STOP ACTIVE] Mutating tool '{}' on node '{}' is blocked ({}). Reset emergency stop in the Console or via POST /api/emergency-stop/reset to resume.",
            tool_name, target_node, reason
        );
        let ks_dur = started.elapsed().as_millis() as u64;
        let ks_sum: String = msg.chars().take(200).collect();
        let _ = state
            .storage
            .record_tool_event(
                &event_id,
                session_id,
                target_node,
                tool_name,
                &risk_label,
                &args_audit,
                &ks_sum,
                "blocked_killswitch",
                ks_dur,
            )
            .await;
        let _ = state.event_tx.send(ConsoleEvent::ToolFinished {
            event_id,
            session_id: session_id.to_string(),
            tool: tool_name.to_string(),
            ok: false,
            duration_ms: ks_dur,
            summary: ks_sum,
        });
        return JsonRpcResponse::ok(
            id,
            json!({ "isError": true, "content": [{ "type": "text", "text": msg }] }),
        );
    }

    let _desktop_acting_guard = if is_mutating_desktop_tool(tool_name, &args) {
        match state.desktop_locks.try_acquire(target_node) {
            Some(guard) => Some(guard),
            None => {
                let msg = format!(
                    "[DESKTOP BUSY] Another desktop action is currently executing on node '{}'. Wait briefly and retry '{}' to avoid interleaved input.",
                    target_node, tool_name
                );
                let _ = state.event_tx.send(ConsoleEvent::ToolFinished {
                    event_id,
                    session_id: session_id.to_string(),
                    tool: tool_name.to_string(),
                    ok: false,
                    duration_ms: started.elapsed().as_millis() as u64,
                    summary: msg.chars().take(200).collect(),
                });
                return JsonRpcResponse::ok(
                    id,
                    json!({ "isError": true, "content": [{ "type": "text", "text": msg }] }),
                );
            }
        }
    } else {
        None
    };

    if risk == RiskLevel::L2 {
        let summary = serde_json::to_string(&args).unwrap_or_default();
        if let Err(e) = state
            .approvals
            .request_or_bypass(state, session_id, target_node, tool_name, &summary)
            .await
        {
            let err_s = e.to_string();
            let _ = state
                .storage
                .record_tool_event(
                    &event_id,
                    session_id,
                    target_node,
                    tool_name,
                    &risk_label,
                    &args_audit,
                    &err_s.chars().take(200).collect::<String>(),
                    "rejected",
                    started.elapsed().as_millis() as u64,
                )
                .await;
            return JsonRpcResponse::ok(
                id,
                json!({ "isError": true, "content": [{ "type": "text", "text": err_s }] }),
            );
        }
    }

    let is_remote_capable = matches!(
        tool_name,
        "fs_read"
            | "fs_patch"
            | "git_status_diff"
            | "shell_exec"
            | "job_poll"
            | "job_kill"
            | "ops_sys_info"
            | "ops_docker_ps"
            | "ops_docker_logs"
            | "fs_write"
            | "fs_delete"
            | "fs_glob"
            | "fs_grep"
            | "ops_docker_action"
            | "pc_screenshot"
            | "pc_clipboard"
            | "pc_open"
            | "pc_notify"
            | "pc_window_list"
            | "pc_process_kill"
    ) || fd_tools_desktop::is_desktop_tool(tool_name)
        || fd_tools_browser::is_browser_tool(tool_name);

    let use_guard_loop =
        (target_node != "local" && is_remote_capable) || fd_tools_desktop::is_desktop_tool(tool_name);
    let exec_res: anyhow::Result<String> = if use_guard_loop {
        // Never trust caller-supplied guard approval tokens; strip top-level and per-step keys before dispatch.
        let mut sanitized_args = args.clone();
        if let Some(obj) = sanitized_args.as_object_mut() {
            obj.remove("__fd_guard_approved_hash");
            obj.remove("__fd_guard_resume_step");
            if let Some(steps) = obj.get_mut("steps").and_then(|v| v.as_array_mut()) {
                for step in steps.iter_mut() {
                    if let Some(step_obj) = step.as_object_mut() {
                        step_obj.remove("__fd_guard_approved_hash");
                        step_obj.remove("__fd_guard_resume_step");
                    }
                }
            }
        }

        const MAX_GUARD_APPROVALS: usize = 4;
        let mut current_args = sanitized_args.clone();
        let mut approval_rounds: usize = 0;
        let mut last_approved_key: Option<(Option<u64>, String)> = None;

        loop {
            let attempt = if target_node != "local" && is_remote_capable {
                state
                    .nodes
                    .invoke_remote(target_node, session_id, tool_name, current_args.clone())
                    .await
                    .map(|v| v.as_str().map(|s| s.to_string()).unwrap_or_else(|| v.to_string()))
            } else {
                fd_tools_desktop::exec_desktop_tool(tool_name, &current_args).await
            };

            match attempt {
                Ok(ok) => break Ok(ok),
                Err(err) => {
                    let err_msg = err.to_string();
                    let Some(pos) = err_msg.find("SENSITIVE_GUARD_BLOCKED:") else {
                        break Err(err);
                    };
                    if approval_rounds >= MAX_GUARD_APPROVALS {
                        break Err(err);
                    }
                    let json_part = err_msg[pos + "SENSITIVE_GUARD_BLOCKED:".len()..].trim();
                    let parsed = serde_json::from_str::<Value>(json_part).ok();
                    let frame_hash = parsed
                        .as_ref()
                        .and_then(|v| v.get("frame_hash"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    if frame_hash.is_empty() {
                        break Err(err);
                    }
                    let failed_step_index = parsed
                        .as_ref()
                        .and_then(|v| v.get("failed_step_index"))
                        .and_then(|v| v.as_u64());
                    let approval_key = (failed_step_index, frame_hash.clone());
                    if last_approved_key.as_ref() == Some(&approval_key) {
                        break Err(err);
                    }
                    let tier = parsed
                        .as_ref()
                        .and_then(|v| v.get("guard_tier"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("page");
                    let matched_rule = parsed
                        .as_ref()
                        .and_then(|v| v.get("matched_rule"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("sensitive");
                    let pkg = parsed
                        .as_ref()
                        .and_then(|v| v.get("package"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("unknown");
                    let target_summary = parsed
                        .as_ref()
                        .and_then(|v| v.get("target_summary"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    let step_suffix = failed_step_index
                        .map(|idx| format!(" step={idx}"))
                        .unwrap_or_default();
                    let approval_summary = format!(
                        "[SENSITIVE GUARD:{tier}] rule={matched_rule} pkg={pkg} frame={frame_hash}{step_suffix} target=\"{target_summary}\""
                    );
                    if let Err(reject_err) = state
                        .approvals
                        .request_once(
                            state,
                            session_id,
                            target_node,
                            tool_name,
                            &approval_summary,
                        )
                        .await
                    {
                        break Err(reject_err);
                    }
                    approval_rounds += 1;
                    last_approved_key = Some(approval_key);
                    current_args = sanitized_args.clone();
                    if let Some(obj) = current_args.as_object_mut() {
                        obj.insert(
                            "__fd_guard_approved_hash".to_string(),
                            Value::String(frame_hash),
                        );
                        if tool_name == "desktop_batch" {
                            if let Some(idx) = failed_step_index {
                                obj.insert(
                                    "__fd_guard_resume_step".to_string(),
                                    Value::Number(idx.into()),
                                );
                            }
                        }
                    }
                }
            }
        }
    } else if tool_name.starts_with("mcp__") {
        state
            .mcp_proxy
            .call_aggregated(tool_name, args.clone())
            .await
            .map(|v| v.to_string())
    } else if fd_tools_desktop::is_desktop_tool(tool_name) {
        fd_tools_desktop::exec_desktop_tool(tool_name, &args).await
    } else if fd_tools_browser::is_browser_tool(tool_name) {
        fd_tools_browser::exec_browser_tool(&state.workspace_root, tool_name, &args).await
    } else {
        match tool_name {
            "fs_read" => fd_tools_dev::exec_fs_read(&state.workspace_root, &args).await,
            "fs_write" => fd_tools_dev::exec_fs_write(&state.workspace_root, &args).await,
            "fs_patch" => fd_tools_dev::exec_fs_patch(&state.workspace_root, &args).await,
            "fs_delete" => fd_tools_dev::exec_fs_delete(&state.workspace_root, &args).await,
            "fs_glob" => fd_tools_dev::exec_fs_glob(&state.workspace_root, &args).await,
            "fs_grep" => fd_tools_dev::exec_fs_grep(&state.workspace_root, &args).await,
            "git_status_diff" => fd_tools_dev::exec_git_status_diff(&state.workspace_root, &args).await,
            "shell_exec" => {
                let cmd = args["command"].as_str().unwrap_or("");
                let timeout = args.get("timeout_sec").and_then(|v| v.as_u64()).unwrap_or(8).min(20);
                let cwd = match args.get("cwd").and_then(|v| v.as_str()) {
                    Some(sub) => match resolve_safe_path(&state.workspace_root, sub) {
                        Ok(p) => p,
                        Err(e) => {
                            return JsonRpcResponse::ok(
                                id,
                                json!({ "isError": true, "content": [{ "type": "text", "text": e.to_string() }] }),
                            )
                        }
                    },
                    None => state.workspace_root.clone(),
                };
                state.jobs.spawn_and_wait(cmd, &cwd, timeout).await.map(|v| v.to_string())
            }
            "job_poll" => {
                let jid = args["job_id"].as_str().unwrap_or("");
                let after = args.get("after_seq").and_then(|v| v.as_u64()).unwrap_or(0);
                state.jobs.poll(jid, after).await.map(|v| v.to_string())
            }
            "job_kill" => {
                let jid = args["job_id"].as_str().unwrap_or("");
                state.jobs.kill(jid).await.map(|v| v.to_string())
            }
            "artifact_read" => {
                let aid = args["artifact_id"].as_str().unwrap_or("");
                let off = args.get("offset").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                let lim = args.get("limit").and_then(|v| v.as_u64()).unwrap_or(4000) as usize;
                state.storage.read_artifact(aid, off, lim).await
            }
            "discover_tools" => {
                let all_tools = collect_all_tool_schemas(state).await;
                Ok(tool_profile::exec_discover_tools(&all_tools, &args).to_string())
            }
            "cluster_list_nodes" => Ok(state.nodes.list_nodes().await.to_string()),
            "skill_list" => state.skills.list().map(|v| serde_json::to_string_pretty(&v).unwrap()),
            "skill_load" => state.skills.load(args["name"].as_str().unwrap_or("")),
            "ops_sys_info" => fd_tools_ops::exec_ops_sys_info(&args).await,
            "ops_docker_ps" => fd_tools_ops::exec_ops_docker_ps(&args).await,
            "ops_docker_logs" => fd_tools_ops::exec_ops_docker_logs(&args).await,
            "ops_docker_action" => fd_tools_ops::exec_ops_docker_action(&args).await,
            "pc_screenshot" => fd_tools_ops::exec_pc_screenshot(&state.workspace_root, &args).await,
            "pc_clipboard" => fd_tools_ops::exec_pc_clipboard(&args).await,
            "pc_open" => fd_tools_ops::exec_pc_open(&args).await,
            "pc_notify" => fd_tools_ops::exec_pc_notify(&args).await,
            "pc_window_list" => fd_tools_ops::exec_pc_window_list().await,
            "pc_process_kill" => fd_tools_ops::exec_pc_process_kill(&args).await,
            _ => Err(anyhow::anyhow!("Unknown tool: {}", tool_name)),
        }
    };

    let duration_ms = started.elapsed().as_millis() as u64;
    let should_redact = matches!(
        tool_name,
        "fs_read" | "fs_grep" | "git_status_diff" | "shell_exec" | "job_poll" | "ops_docker_logs"
    );

    match exec_res {
        Ok(raw) => {
            if matches!(
                tool_name,
                "desktop_screenshot"
                    | "pc_screenshot"
                    | "desktop_click"
                    | "desktop_type"
                    | "desktop_press"
                    | "desktop_click_at"
                    | "desktop_scroll_at"
                    | "desktop_drag"
                    | "desktop_input_paste"
                    | "desktop_batch"
                    | "desktop_control"
                    | "desktop_window"
                    | "browser_screenshot"
                    | "browser_navigate_snapshot"
                    | "browser_click"
                    | "browser_type"
                    | "browser_press"
                    | "browser_scroll"
            ) {
                let max_edge = args
                    .get("max_edge")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(fd_core::vision::DEFAULT_MAX_EDGE as u64) as u32;
                let jpeg_quality = args
                    .get("jpeg_quality")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(fd_core::vision::DEFAULT_JPEG_QUALITY as u64) as u8;
                let crop = fd_core::vision::parse_crop_arg(args.get("crop"));
                let grid = args.get("grid").and_then(|v| v.as_bool()).unwrap_or(false);
                let env_inline = std::env::var("PRAXLINK_INLINE_IMAGE_TEXT").or_else(|_| std::env::var("FORGEDOCK_INLINE_IMAGE_TEXT"))
                    .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
                    .unwrap_or(false);
                let include_base64 = args
                    .get("include_base64")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(env_inline);
                let target_scope = args
                    .get("window_id")
                    .or_else(|| args.get("app"))
                    .or_else(|| args.get("tab_id"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("screen");
                let gate_key = format!("{}:{}:{}", target_node, tool_name, target_scope);
                let vis_opts = fd_core::vision::VisionOptions {
                    max_edge,
                    quality: jpeg_quality,
                    crop,
                    grid,
                    include_base64,
                };
                if let Some(vis) = fd_core::vision::extract_and_compress_mcp_image_with_options(
                    &raw,
                    &state.vision_gate,
                    &gate_key,
                    target_node,
                    vis_opts,
                ) {
                    let vis_summary = format!(
                        "image/jpeg ({} B b64{}) on {}",
                        vis.image_base64.len(),
                        if vis.inline_in_text { ", inline" } else { "" },
                        target_node
                    );
                    let _ = state
                        .storage
                        .record_tool_event(
                            &event_id,
                            session_id,
                            target_node,
                            tool_name,
                            &risk_label,
                            &args_audit,
                            &vis_summary,
                            "ok",
                            duration_ms,
                        )
                        .await;
                    let _ = state.event_tx.send(ConsoleEvent::ToolFinished {
                        event_id,
                        session_id: session_id.to_string(),
                        tool: tool_name.to_string(),
                        ok: true,
                        duration_ms,
                        summary: vis_summary,
                    });
                    let content = if vis.inline_in_text {
                        json!([
                            { "type": "text", "text": vis.metadata_json }
                        ])
                    } else {
                        json!([
                            { "type": "text", "text": vis.metadata_json },
                            { "type": "image", "data": vis.image_base64, "mimeType": vis.mime_type }
                        ])
                    };
                    return JsonRpcResponse::ok(id, json!({ "content": content }));
                }
            }

            let safe_raw = if should_redact {
                redact_secrets(&raw)
            } else {
                raw
            };
            let text = state.storage.maybe_offload(session_id, "stdout", safe_raw).await.unwrap_or_default();
            let ok_summary: String = text.chars().take(160).collect();
            let _ = state
                .storage
                .record_tool_event(
                    &event_id,
                    session_id,
                    target_node,
                    tool_name,
                    &risk_label,
                    &args_audit,
                    &ok_summary,
                    "ok",
                    duration_ms,
                )
                .await;
            let _ = state.event_tx.send(ConsoleEvent::ToolFinished {
                event_id,
                session_id: session_id.to_string(),
                tool: tool_name.to_string(),
                ok: true,
                duration_ms,
                summary: ok_summary,
            });
            JsonRpcResponse::ok(id, json!({ "content": [{ "type": "text", "text": text }] }))
        }
        Err(e) => {
            let err_text = format!("{:#}", e);
            let err_summary: String = err_text.chars().take(200).collect();
            let _ = state
                .storage
                .record_tool_event(
                    &event_id,
                    session_id,
                    target_node,
                    tool_name,
                    &risk_label,
                    &args_audit,
                    &err_summary,
                    "error",
                    duration_ms,
                )
                .await;
            let _ = state.event_tx.send(ConsoleEvent::ToolFinished {
                event_id,
                session_id: session_id.to_string(),
                tool: tool_name.to_string(),
                ok: false,
                duration_ms,
                summary: err_summary,
            });
            JsonRpcResponse::ok(
                id,
                json!({ "isError": true, "content": [{ "type": "text", "text": err_text }] }),
            )
        }
    }
}


#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    async fn spawn_test_hub_with_auth(auth: AuthTokens) -> (String, PathBuf, HubState) {
        let ws = std::env::temp_dir().join(format!("fd_hub_test_{}", Uuid::new_v4().simple()));
        std::fs::create_dir_all(&ws).unwrap();
        let storage = Storage::connect("sqlite::memory:").await.unwrap();
        let (event_tx, _) = broadcast::channel(64);
        let state = HubState {
            workspace_root: ws.clone(),
            auth,
            storage,
            policy: Arc::new(PolicyEngine::default()),
            jobs: JobManager::new(None),
            nodes: mesh::NodeRegistry::default(),
            approvals: approval::ApprovalManager::default(),
            skills: SkillLoader::new(ws.join(".praxlink/skills")),
            mcp_proxy: McpAggregator::default(),
            event_tx,
            vision_gate: Arc::new(fd_core::vision::FrameChangeGate::default()),
            killswitch: Arc::new(KillSwitch::default()),
            desktop_locks: Arc::new(DesktopActingLocks::default()),
            addons: addons::AddonManager::default(),
            pairing: pairing::PairingManager::default(),
            tool_profile: ToolProfile::Full,
        };
        let app = build_router(state.clone());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app.into_make_service_with_connect_info::<std::net::SocketAddr>()).await.unwrap();
        });
        (format!("http://{}", addr), ws, state)
    }

    async fn spawn_test_hub(token: &str) -> (String, PathBuf, HubState) {
        spawn_test_hub_with_auth(AuthTokens::single(token)).await
    }

    #[tokio::test]
    async fn mcp_enforces_bearer_and_path_token_auth() {
        let (base, ws, _) = spawn_test_hub("super-secret-token").await;
        let client = reqwest::Client::new();
        let ping = json!({"jsonrpc": "2.0", "id": 1, "method": "ping", "params": {}});

        let r_unauth = client.post(format!("{}/mcp", base)).json(&ping).send().await.unwrap();
        assert_eq!(r_unauth.status(), reqwest::StatusCode::UNAUTHORIZED);

        let r_wrong = client
            .post(format!("{}/mcp", base))
            .header("Authorization", "Bearer wrong-token")
            .json(&ping)
            .send()
            .await
            .unwrap();
        assert_eq!(r_wrong.status(), reqwest::StatusCode::UNAUTHORIZED);

        let r_bearer = client
            .post(format!("{}/mcp", base))
            .header("Authorization", "Bearer super-secret-token")
            .json(&ping)
            .send()
            .await
            .unwrap();
        assert_eq!(r_bearer.status(), reqwest::StatusCode::OK);

        let r_path = client
            .post(format!("{}/mcp/super-secret-token", base))
            .json(&ping)
            .send()
            .await
            .unwrap();
        assert_eq!(r_path.status(), reqwest::StatusCode::OK);

        let _ = std::fs::remove_dir_all(&ws);
    }

    #[test]
    fn tokenless_access_requires_a_loopback_peer() {
        let mut h = axum::http::HeaderMap::new();
        h.insert("host", "127.0.0.1:8765".parse().unwrap());
        let addr = |s: &str| Some(s.parse::<std::net::SocketAddr>().unwrap());
        assert!(super::tokenless_allowed(addr("127.0.0.1:5000"), &h));
        assert!(super::tokenless_allowed(addr("[::1]:5000"), &h));
        assert!(super::tokenless_allowed(addr("[::ffff:127.0.0.1]:5000"), &h));
        // A forged Host header from another machine must not pass.
        assert!(!super::tokenless_allowed(addr("203.0.113.10:5000"), &h));
        assert!(!super::tokenless_allowed(None, &h));
    }

    #[tokio::test]
    async fn api_routes_block_cross_origin_and_forwarded_but_allow_loopback_or_bearer() {
        let (base, ws, _) = spawn_test_hub("hub-token-xyz").await;
        let client = reqwest::Client::new();

        // Direct loopback console call (no Origin or loopback Origin) succeeds
        let r_local = client
            .get(format!("{}/api/jobs", base))
            .header("Origin", "http://127.0.0.1:5173")
            .send()
            .await
            .unwrap();
        assert_eq!(r_local.status(), reqwest::StatusCode::OK);

        // Cross-origin attacker page is blocked
        let r_evil_origin = client
            .get(format!("{}/api/jobs", base))
            .header("Origin", "https://evil.example")
            .send()
            .await
            .unwrap();
        assert_eq!(r_evil_origin.status(), reqwest::StatusCode::UNAUTHORIZED);

        // Reverse-proxied unauthenticated call is blocked
        let r_forwarded = client
            .get(format!("{}/api/approvals", base))
            .header("X-Forwarded-For", "203.0.113.10")
            .send()
            .await
            .unwrap();
        assert_eq!(r_forwarded.status(), reqwest::StatusCode::UNAUTHORIZED);

        // Valid Bearer bypasses Origin/X-Forwarded-For restriction
        let r_bearer = client
            .get(format!("{}/api/approvals", base))
            .header("X-Forwarded-For", "203.0.113.10")
            .header("Authorization", "Bearer hub-token-xyz")
            .send()
            .await
            .unwrap();
        assert_eq!(r_bearer.status(), reqwest::StatusCode::OK);

        let _ = std::fs::remove_dir_all(&ws);
    }

    #[tokio::test]
    async fn mcp_fs_read_redacts_secrets_automatically() {
        let (base, ws, _) = spawn_test_hub("redact-token").await;
        std::fs::write(
            ws.join(".env"),
            "APP_ENV=prod
OPENAI_API_KEY=sk-proj-1234567890abcdefghijklmnop
",
        )
        .unwrap();

        let client = reqwest::Client::new();
        let req = json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "fs_read",
                "arguments": { "path": ".env" }
            }
        });
        let resp: Value = client
            .post(format!("{}/mcp", base))
            .header("Authorization", "Bearer redact-token")
            .json(&req)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();

        let text = resp["result"]["content"][0]["text"].as_str().unwrap_or("");
        assert!(text.contains("APP_ENV=prod"));
        assert!(text.contains("[REDACTED:API_KEY]"));
        assert!(!text.contains("sk-proj-1234567890abcdefghijklmnop"));

        let _ = std::fs::remove_dir_all(&ws);
    }

    #[tokio::test]
    async fn approval_queue_resolves_approve_and_deny() {
        let (_base, ws, state) = spawn_test_hub("approve-token").await;

        let state_bg = state.clone();
        let handle = tokio::spawn(async move {
            state_bg
                .approvals
                .request_or_bypass(&state_bg, "s1", "local", "fs_delete", r#"{"path":"x"}"#)
                .await
        });

        // Wait briefly for the pending approval to register
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let list = state.approvals.list_pending().await;
        assert_eq!(list.len(), 1);
        let req_id = list[0].approval_id.clone();

        assert!(state
            .approvals
            .decide(&req_id, approval::ApprovalDecision::ApprovedOnce, None)
            .await.is_ok());
        assert!(handle.await.unwrap().is_ok());

        // Also test Rejected path
        let state_bg2 = state.clone();
        let handle2 = tokio::spawn(async move {
            state_bg2
                .approvals
                .request_or_bypass(&state_bg2, "s2", "local", "fs_delete", r#"{"path":"y"}"#)
                .await
        });
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let list2 = state.approvals.list_pending().await;
        assert_eq!(list2.len(), 1);
        let req_id2 = list2[0].approval_id.clone();
        assert!(state
            .approvals
            .decide(
                &req_id2,
                approval::ApprovalDecision::Rejected,
                Some("denied in test".into()),
            )
            .await.is_ok());
        assert!(handle2.await.unwrap().is_err());

        let _ = std::fs::remove_dir_all(&ws);
    }

    #[tokio::test]
    async fn console_fleet_sysinfo_and_node_invoke_broadcast_work() {
        let (base, ws, _) = spawn_test_hub("fleet-token").await;
        let client = reqwest::Client::new();

        let fleet: Value = client
            .get(format!("{}/api/fleet/sysinfo", base))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(fleet.get("local").and_then(|v| v.get("cpu")).is_some());

        let invoke_res: Value = client
            .post(format!("{}/api/nodes/local/invoke", base))
            .json(&json!({ "tool": "shell_exec", "args": { "command": "echo multi_node_ok" } }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(invoke_res["ok"], true);
        assert!(invoke_res["result"].to_string().contains("multi_node_ok"));

        let bcast: Value = client
            .post(format!("{}/api/nodes/broadcast", base))
            .json(&json!({
                "nodes": ["local", "offline-node"],
                "tool": "shell_exec",
                "args": { "command": "echo bcast_hi" }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let arr = bcast["results"].as_array().unwrap();
        assert_eq!(arr.len(), 2);
        assert_eq!(arr[0]["ok"], true);
        assert_eq!(arr[1]["ok"], false);

        let _ = std::fs::remove_dir_all(&ws);
    }

    #[tokio::test]
    async fn role_scoped_tokens_isolate_node_mcp_and_admin_endpoints() {
        let auth = AuthTokens {
            admin_token: "adm-secret-001".to_string(),
            mcp_token: "mcp-secret-002".to_string(),
            node_token: "nod-secret-003".to_string(),
        };
        let (base, ws, state) = spawn_test_hub_with_auth(auth).await;
        let client = reqwest::Client::new();
        let ping = json!({"jsonrpc": "2.0", "id": 1, "method": "ping", "params": {}});

        // /health reports token_isolation = true and node_isolated = true without leaking tokens
        let health: Value = client
            .get(format!("{}/health", base))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(health["token_isolation"], true);
        assert_eq!(health["node_isolated"], true);
        let health_str = health.to_string();
        assert!(!health_str.contains("adm-secret-001"));
        assert!(!health_str.contains("mcp-secret-002"));
        assert!(!health_str.contains("nod-secret-003"));

        // 1. node_token MUST be rejected on /mcp (both Bearer and Path) and /api/*
        let r_node_mcp_bearer = client
            .post(format!("{}/mcp", base))
            .header("Authorization", "Bearer nod-secret-003")
            .json(&ping)
            .send()
            .await
            .unwrap();
        assert_eq!(r_node_mcp_bearer.status(), reqwest::StatusCode::UNAUTHORIZED);

        let r_node_mcp_path = client
            .post(format!("{}/mcp/nod-secret-003", base))
            .json(&ping)
            .send()
            .await
            .unwrap();
        assert_eq!(r_node_mcp_path.status(), reqwest::StatusCode::UNAUTHORIZED);

        let r_node_api = client
            .get(format!("{}/api/approvals", base))
            .header("X-Forwarded-For", "198.51.100.7")
            .header("Authorization", "Bearer nod-secret-003")
            .send()
            .await
            .unwrap();
        assert_eq!(r_node_api.status(), reqwest::StatusCode::UNAUTHORIZED);

        // 2. mcp_token MUST succeed on /mcp (Bearer & Path) but be rejected on /api/*
        let r_mcp_ok = client
            .post(format!("{}/mcp", base))
            .header("Authorization", "Bearer mcp-secret-002")
            .json(&ping)
            .send()
            .await
            .unwrap();
        assert_eq!(r_mcp_ok.status(), reqwest::StatusCode::OK);

        let r_mcp_path_ok = client
            .post(format!("{}/mcp/mcp-secret-002", base))
            .json(&ping)
            .send()
            .await
            .unwrap();
        assert_eq!(r_mcp_path_ok.status(), reqwest::StatusCode::OK);

        let r_mcp_api_blocked = client
            .get(format!("{}/api/approvals", base))
            .header("X-Forwarded-For", "198.51.100.7")
            .header("Authorization", "Bearer mcp-secret-002")
            .send()
            .await
            .unwrap();
        assert_eq!(r_mcp_api_blocked.status(), reqwest::StatusCode::UNAUTHORIZED);

        let r_mcp_invoke_blocked = client
            .post(format!("{}/api/nodes/local/invoke", base))
            .header("X-Forwarded-For", "198.51.100.7")
            .header("Authorization", "Bearer mcp-secret-002")
            .json(&json!({ "tool": "shell_exec", "args": { "command": "echo hi" } }))
            .send()
            .await
            .unwrap();
        assert_eq!(r_mcp_invoke_blocked.status(), reqwest::StatusCode::UNAUTHORIZED);

        // 3. admin_token MUST succeed on both /api/* and /mcp
        let r_admin_api = client
            .get(format!("{}/api/approvals", base))
            .header("X-Forwarded-For", "198.51.100.7")
            .header("Authorization", "Bearer adm-secret-001")
            .send()
            .await
            .unwrap();
        assert_eq!(r_admin_api.status(), reqwest::StatusCode::OK);

        let r_admin_mcp = client
            .post(format!("{}/mcp", base))
            .header("Authorization", "Bearer adm-secret-001")
            .json(&ping)
            .send()
            .await
            .unwrap();
        assert_eq!(r_admin_mcp.status(), reqwest::StatusCode::OK);

        // 4. Node token verification accepts ONLY node_token
        assert!(state.auth.verify_node("nod-secret-003"));
        assert!(!state.auth.verify_node("adm-secret-001"));
        assert!(!state.auth.verify_node("mcp-secret-002"));

        let _ = std::fs::remove_dir_all(&ws);
    }

    #[tokio::test]
    async fn emergency_stop_blocks_mutations_and_resets_cleanly() {
        let (base, ws, state) = spawn_test_hub("ks-token").await;
        let client = reqwest::Client::new();

        // Trigger emergency stop via Console API
        let trig: Value = client
            .post(format!("{}/api/emergency-stop", base))
            .json(&json!({ "reason": "operator Esc Esc" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(trig["active"], true);

        // /health reflects emergency_stopped = true
        let health: Value = client
            .get(format!("{}/health", base))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(health["emergency_stopped"], true);

        // Mutating L1 MCP tool (fs_write) must be blocked
        let write_req = json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "tools/call",
            "params": {
                "name": "fs_write",
                "arguments": { "path": "blocked.txt", "content": "nope" }
            }
        });
        let write_resp: Value = client
            .post(format!("{}/mcp", base))
            .header("Authorization", "Bearer ks-token")
            .json(&write_req)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(write_resp["result"]["isError"], true);
        assert!(write_resp["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("EMERGENCY STOP ACTIVE"));

        // Read-only L0 MCP tool (cluster_list_nodes) must STILL succeed
        let read_req = json!({
            "jsonrpc": "2.0",
            "id": 11,
            "method": "tools/call",
            "params": { "name": "cluster_list_nodes", "arguments": {} }
        });
        let read_resp: Value = client
            .post(format!("{}/mcp", base))
            .header("Authorization", "Bearer ks-token")
            .json(&read_req)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(read_resp["result"].get("isError").is_none());

        // Reset emergency stop and verify fs_write succeeds again
        let reset: Value = client
            .post(format!("{}/api/emergency-stop/reset", base))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(reset["active"], false);

        let write_resp2: Value = client
            .post(format!("{}/mcp", base))
            .header("Authorization", "Bearer ks-token")
            .json(&write_req)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(write_resp2["result"].get("isError").is_none());

        // Verify per-node DesktopActingLocks enforces exclusivity
        let g1 = state.desktop_locks.try_acquire("node-a");
        assert!(g1.is_some());
        assert!(state.desktop_locks.try_acquire("node-a").is_none());
        assert!(state.desktop_locks.try_acquire("node-b").is_some());
        drop(g1);
        assert!(state.desktop_locks.try_acquire("node-a").is_some());

        let _ = std::fs::remove_dir_all(&ws);
    }

    #[tokio::test]
    async fn trusted_node_auto_approves_l2_and_persists() {
        let (base, ws, state) = spawn_test_hub("trust-token").await;
        let client = reqwest::Client::new();

        let resp: Value = client
            .post(format!("{}/api/approvals/trusted-nodes/muse", base))
            .bearer_auth("trust-token")
            .json(&json!({ "trusted": true }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(resp["ok"], true);
        assert_eq!(resp["trusted"], true);
        assert_eq!(resp["trusted_nodes"], json!(["muse"]));

        let persisted = state.storage.list_trusted_nodes().await.unwrap();
        assert_eq!(persisted, vec!["muse".to_string()]);

        state
            .approvals
            .request_or_bypass(&state, "sess-1", "muse", "fs_delete", "remove tmp")
            .await
            .expect("trusted node should bypass L2 approval");

        let resp2: Value = client
            .post(format!("{}/api/approvals/trusted-nodes/muse", base))
            .bearer_auth("trust-token")
            .json(&json!({ "trusted": false }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(resp2["ok"], true);
        assert_eq!(resp2["trusted"], false);
        assert!(state.storage.list_trusted_nodes().await.unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&ws);
    }

    #[tokio::test]
    async fn pairing_create_and_claim_flow() {
        let auth = AuthTokens {
            admin_token: "adm_secret_1".to_string(),
            mcp_token: "mcp_secret_1".to_string(),
            node_token: "node_secret_1".to_string(),
        };
        let (base, ws, state) = spawn_test_hub_with_auth(auth).await;
        let client = reqwest::Client::new();

        let create_resp = client
            .post(format!("{}/api/pairing/create", base))
            .bearer_auth("adm_secret_1")
            .json(&json!({
                "hub_url": "https://myhub.local",
                "node_id": "android-k70",
                "trust_node": true,
                "ttl_sec": 120
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(create_resp.status(), 200);
        let created: Value = create_resp.json().await.unwrap();
        assert_eq!(created["ok"], true);
        assert_eq!(created["hub_ws_url"], "wss://myhub.local/ws/node");
        let code = created["code"].as_str().unwrap().to_string();
        assert!(created["qr_uri"].as_str().unwrap().starts_with("praxlink://pair?"));

        let claim_resp = client
            .post(format!("{}/api/pairing/claim", base))
            .json(&json!({
                "code": code,
                "device_model": "23113RKC6C"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(claim_resp.status(), 200);
        let claimed: Value = claim_resp.json().await.unwrap();
        assert_eq!(claimed["ok"], true);
        assert_eq!(claimed["node_token"], "node_secret_1");
        assert_eq!(claimed["node_id"], "android-k70");
        assert_eq!(claimed["trusted"], true);
        assert!(state.approvals.is_node_trusted("android-k70").await);

        let replay = client
            .post(format!("{}/api/pairing/claim", base))
            .json(&json!({ "code": code }))
            .send()
            .await
            .unwrap();
        assert_eq!(replay.status(), 401);

        let _ = std::fs::remove_dir_all(ws);
    }

    #[test]
    fn desktop_window_vdd_status_is_non_mutating_for_desktop_lock() {
        assert!(!is_mutating_desktop_tool("desktop_window", &json!({"action": "list_displays"})));
        assert!(!is_mutating_desktop_tool("desktop_window", &json!({"action": "vdd_status"})));
        assert!(is_mutating_desktop_tool("desktop_window", &json!({"action": "move_to_display"})));
        assert!(is_mutating_desktop_tool("desktop_window", &json!({"action": "vdd_enable"})));
        assert!(is_mutating_desktop_tool("desktop_window", &json!({"action": "vdd_disable"})));
    }

    #[tokio::test]
    async fn compact_profile_discover_and_invoke_enforces_security_pipeline() {
        let (base, ws, state) = spawn_test_hub("compact-secret-tok").await;
        std::fs::write(ws.join("hello.txt"), "world-123").unwrap();
        let client = reqwest::Client::new();

        // 1. Default full vs query override ?tool_profile=compact
        let list_req = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {}});
        let full_resp: Value = client
            .post(format!("{}/mcp", base))
            .bearer_auth("compact-secret-tok")
            .json(&list_req)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let compact_resp: Value = client
            .post(format!("{}/mcp?tool_profile=compact", base))
            .bearer_auth("compact-secret-tok")
            .json(&list_req)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();

        let full_tools = full_resp["result"]["tools"].as_array().unwrap();
        let compact_tools = compact_resp["result"]["tools"].as_array().unwrap();
        assert!(compact_tools.len() < full_tools.len());
        let compact_names: Vec<&str> = compact_tools
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();
        assert!(compact_names.contains(&"discover_tools"));
        assert!(compact_names.contains(&"invoke_tool"));
        assert!(!compact_names.contains(&"fs_delete"));

        // 2. discover_tools returns folded tool schema on demand
        let disc_resp: Value = client
            .post(format!("{}/mcp?tool_profile=compact", base))
            .bearer_auth("compact-secret-tok")
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {
                    "name": "discover_tools",
                    "arguments": { "names": ["fs_delete", "ops_sys_info"] }
                }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let disc_text = disc_resp["result"]["content"][0]["text"].as_str().unwrap();
        let disc_val: Value = serde_json::from_str(disc_text).unwrap();
        assert_eq!(disc_val["matched_count"], 2);
        assert!(disc_val["tools"][0].get("inputSchema").is_some());

        // 3. invoke_tool executes a real tool and writes audit record under real tool name
        let inv_ok: Value = client
            .post(format!("{}/mcp?tool_profile=compact", base))
            .bearer_auth("compact-secret-tok")
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": {
                    "name": "invoke_tool",
                    "arguments": {
                        "name": "fs_read",
                        "arguments": { "path": "hello.txt" }
                    }
                }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(inv_ok["result"].get("isError").is_none());
        let read_txt = inv_ok["result"]["content"][0]["text"].as_str().unwrap();
        assert!(read_txt.contains("world-123"));

        // Verify SQLite audit logged real tool name `fs_read` (not `invoke_tool`)
        let audited = state
            .storage
            .count_tool_events("fs_read", "ok")
            .await
            .unwrap();
        assert_eq!(audited, 1);

        // 4. Recursive invoke_tool must be rejected immediately
        let inv_rec: Value = client
            .post(format!("{}/mcp", base))
            .bearer_auth("compact-secret-tok")
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "tools/call",
                "params": {
                    "name": "invoke_tool",
                    "arguments": { "name": "invoke_tool", "arguments": {} }
                }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(inv_rec["result"]["isError"], true);
        assert!(inv_rec["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Recursive"));

        // 5. KillSwitch must block mutating tool invoked via invoke_tool
        state.killswitch.trigger("test stop");
        let inv_ks: Value = client
            .post(format!("{}/mcp", base))
            .bearer_auth("compact-secret-tok")
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 5,
                "method": "tools/call",
                "params": {
                    "name": "invoke_tool",
                    "arguments": {
                        "name": "fs_write",
                        "arguments": { "path": "blocked.txt", "content": "nope" }
                    }
                }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(inv_ks["result"]["isError"], true);
        assert!(inv_ks["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("EMERGENCY STOP ACTIVE"));
        assert!(!ws.join("blocked.txt").exists());
        state.killswitch.reset();

        // 6. L2 tool invoked via invoke_tool must trigger HITL approval and respect rejection
        let base_for_l2 = base.clone();
        let client_for_l2 = client.clone();
        let l2_call = tokio::spawn(async move {
            client_for_l2
                .post(format!("{}/mcp", base_for_l2))
                .bearer_auth("compact-secret-tok")
                .json(&json!({
                    "jsonrpc": "2.0",
                    "id": 6,
                    "method": "tools/call",
                    "params": {
                        "name": "invoke_tool",
                        "arguments": {
                            "name": "fs_delete",
                            "arguments": { "path": "hello.txt" }
                        }
                    }
                }))
                .send()
                .await
                .unwrap()
                .json::<Value>()
                .await
                .unwrap()
        });

        let mut approval_id = String::new();
        for _ in 0..30 {
            let pending = state.approvals.list_pending().await;
            if let Some(p) = pending.first() {
                assert_eq!(p.tool, "fs_delete");
                approval_id = p.approval_id.clone();
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert!(!approval_id.is_empty(), "L2 tool via invoke_tool must enqueue approval");

        let decide_resp = client
            .post(format!("{}/api/approvals/{}/decide", base, approval_id))
            .bearer_auth("compact-secret-tok")
            .json(&json!({ "decision": "rejected", "note": "denied in test" }))
            .send()
            .await
            .unwrap();
        assert_eq!(decide_resp.status(), 200);

        let l2_res = l2_call.await.unwrap();
        assert_eq!(l2_res["result"]["isError"], true);
        assert!(ws.join("hello.txt").exists(), "rejected fs_delete must not delete file");

        // 7. /health exposes tool_profile
        let health: Value = client
            .get(format!("{}/health", base))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(health["tool_profile"], "full");

        let _ = std::fs::remove_dir_all(ws);
    }
}
