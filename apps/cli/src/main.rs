use anyhow::{anyhow, Context, Result};
use clap::{Parser, Subcommand};
use fd_core::PolicyEngine;
use fd_hub::{
    addons::{AddonKind, AddonManager, AddonStatus},
    approval::ApprovalManager,
    build_router,
    events::ConsoleEvent,
    mesh::NodeRegistry,
    AuthTokens, HubState, ToolProfile,
};
use fd_mcp_proxy::{
    skills::SkillLoader,
    upstream::{load_mcp_config, McpAggregator, UpstreamServerConfig},
};
use fd_runner::{build_hub_candidates, redact_url_for_log, resolve_effective_proxy, run_node_loop, RunnerConfig};
use fd_storage::Storage;
use fd_tools_dev::job::{JobManager, JobOutputLine};
use std::{collections::HashMap, net::SocketAddr, path::PathBuf, sync::Arc};
use tokio::sync::broadcast;
use tracing_subscriber::EnvFilter;

mod doctor;
mod install_mcp;

#[derive(Parser)]
#[command(
    name = "praxlink",
    version,
    about = "Engineering-grade Multi-Node MCP Runtime"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    Local {
        #[arg(long, default_value = ".")]
        workspace: PathBuf,
        #[arg(long, default_value = "127.0.0.1:8765")]
        listen: SocketAddr,
        /// Admin token for Hub management APIs (`/api/*`) and fallback default for MCP & Node
        #[arg(long, env = "PRAXLINK_TOKEN", default_value = "dev-token-change-me")]
        token: String,
        /// Optional dedicated token for AI MCP clients (`/mcp` & `/mcp/{token}`). Cannot call `/api/*`.
        #[arg(long, env = "PRAXLINK_MCP_TOKEN")]
        mcp_token: Option<String>,
        /// Optional dedicated token for remote nodes (`/ws/node`). Cannot call `/mcp` or `/api/*`.
        #[arg(long, env = "PRAXLINK_NODE_TOKEN")]
        node_token: Option<String>,
        /// Auto-generate distinct random MCP and Node tokens at startup if not explicitly provided
        #[arg(long, default_value_t = false)]
        auto_split_tokens: bool,
        #[arg(long, default_value = ".praxlink/skills")]
        skills_dir: PathBuf,
        /// Optional JSON file listing upstream stdio MCP servers to mount ({"mcpServers": {...}})
        #[arg(long)]
        mcp_config: Option<PathBuf>,
        /// Mount external `agent-desktop mcp` binary from PATH as an upstream MCP server
        #[arg(long, default_value_t = false)]
        enable_desktop: bool,
        /// Optional external tunnel addon to auto-start on boot (tsbridge | cloudflared | ngrok)
        #[arg(long)]
        tunnel: Option<String>,
        /// MCP tools/list exposure profile: 'full' (default, all tools) or 'compact' (core tools + discover_tools/invoke_tool)
        #[arg(long, env = "PRAXLINK_TOOL_PROFILE", default_value = "full")]
        tool_profile: String,
        /// Loopback WebSocket port for the PraxLink MV3 browser extension bridge (0 to disable)
        #[arg(long, env = "PRAXLINK_BROWSER_BRIDGE_PORT", default_value_t = fd_tools_browser::bridge::DEFAULT_BRIDGE_PORT)]
        browser_bridge_port: u16,
    },
    Hub {
        #[arg(long, default_value = "0.0.0.0:8765")]
        listen: SocketAddr,
        /// Admin token for Hub management APIs (`/api/*`) and fallback default for MCP & Node
        #[arg(long, env = "PRAXLINK_TOKEN")]
        token: String,
        /// Optional dedicated token for AI MCP clients (`/mcp` & `/mcp/{token}`). Cannot call `/api/*`.
        #[arg(long, env = "PRAXLINK_MCP_TOKEN")]
        mcp_token: Option<String>,
        /// Optional dedicated token for remote nodes (`/ws/node`). Cannot call `/mcp` or `/api/*`.
        #[arg(long, env = "PRAXLINK_NODE_TOKEN")]
        node_token: Option<String>,
        /// Auto-generate distinct random MCP and Node tokens at startup if not explicitly provided
        #[arg(long, default_value_t = false)]
        auto_split_tokens: bool,
        #[arg(long, default_value = ".praxlink/skills")]
        skills_dir: PathBuf,
        /// Optional JSON file listing upstream stdio MCP servers to mount ({"mcpServers": {...}})
        #[arg(long)]
        mcp_config: Option<PathBuf>,
        /// Mount external `agent-desktop mcp` binary from PATH as an upstream MCP server
        #[arg(long, default_value_t = false)]
        enable_desktop: bool,
        /// Optional external tunnel addon to auto-start on boot (tsbridge | cloudflared | ngrok)
        #[arg(long)]
        tunnel: Option<String>,
        /// MCP tools/list exposure profile: 'full' (default, all tools) or 'compact' (core tools + discover_tools/invoke_tool)
        #[arg(long, env = "PRAXLINK_TOOL_PROFILE", default_value = "full")]
        tool_profile: String,
        /// Loopback WebSocket port for the PraxLink MV3 browser extension bridge (0 to disable)
        #[arg(long, env = "PRAXLINK_BROWSER_BRIDGE_PORT", default_value_t = fd_tools_browser::bridge::DEFAULT_BRIDGE_PORT)]
        browser_bridge_port: u16,
    },
    Node {
        #[arg(long)]
        hub: String,
        /// Optional fallback Hub WebSocket URLs (repeatable or comma-separated via PRAXLINK_HUB_FALLBACK)
        #[arg(long = "hub-fallback", env = "PRAXLINK_HUB_FALLBACK", value_delimiter = ',')]
        hub_fallback: Vec<String>,
        #[arg(long)]
        id: String,
        #[arg(long, default_value = ".")]
        workspace: PathBuf,
        /// Node mesh token (reads PRAXLINK_NODE_TOKEN / PRAXLINK_TOKEN, with legacy FORGEDOCK_* fallback)
        #[arg(long, env = "PRAXLINK_NODE_TOKEN")]
        token: Option<String>,
        /// Optional outbound proxy URL (http://, socks5://, socks5h://). Falls back to HTTPS_PROXY/HTTP_PROXY/ALL_PROXY.
        #[arg(long, env = "PRAXLINK_PROXY")]
        proxy: Option<String>,
        /// Ignore environment proxy variables (HTTPS_PROXY/HTTP_PROXY/ALL_PROXY) and connect directly
        #[arg(long, default_value_t = false)]
        no_proxy: bool,
        /// Loopback WebSocket port for the PraxLink MV3 browser extension bridge on this node (0 to disable)
        #[arg(long, env = "PRAXLINK_BROWSER_BRIDGE_PORT", default_value_t = fd_tools_browser::bridge::DEFAULT_BRIDGE_PORT)]
        browser_bridge_port: u16,
    },
    /// Manage optional external tunnel addons (tsbridge, cloudflared, ngrok)
    Addon {
        #[command(subcommand)]
        action: AddonCommands,
    },
    /// Diagnose local PraxLink runtime, workspace, config, paths, and optional dependencies
    Doctor {
        #[arg(long, default_value = ".")]
        workspace: PathBuf,
        #[arg(long, default_value = ".praxlink/skills")]
        skills_dir: PathBuf,
        /// Optional upstream MCP config JSON to validate
        #[arg(long)]
        mcp_config: Option<PathBuf>,
        /// Optional Hub URL or host:port to probe /health
        #[arg(long)]
        hub: Option<String>,
        /// Emit structured JSON report
        #[arg(long, default_value_t = false)]
        json: bool,
        /// Exit non-zero on warnings as well as failures
        #[arg(long, default_value_t = false)]
        strict: bool,
        /// Redact home paths, private hosts/IPs, and credentials for safe bug reporting
        #[arg(long, default_value_t = false)]
        redact: bool,
    },
    /// Generate or safely merge PraxLink MCP client configuration (JSON)
    InstallMcp {
        /// Target client: claude-desktop | claude-code | cursor | windsurf | vscode | cline | all
        #[arg(long)]
        target: Option<String>,
        /// Custom MCP JSON config file path (overrides default path for target)
        #[arg(long)]
        path: Option<PathBuf>,
        /// Server entry name under mcpServers (or servers for vscode)
        #[arg(long, default_value = "praxlink")]
        name: String,
        /// PraxLink Streamable HTTP MCP endpoint URL
        #[arg(long, default_value = "http://127.0.0.1:8765/mcp")]
        url: String,
        /// Optional Bearer token (or path token with --path-auth); reads PRAXLINK_MCP_TOKEN
        #[arg(long, env = "PRAXLINK_MCP_TOKEN")]
        token: Option<String>,
        /// Embed token in URL path (/mcp/<token>) instead of Authorization header
        #[arg(long, default_value_t = false)]
        path_auth: bool,
        /// Optional MCP tool exposure profile ('full' | 'compact'; appends ?tool_profile=compact when compact)
        #[arg(long)]
        tool_profile: Option<String>,
        /// Print merged JSON preview without modifying any files
        #[arg(long, default_value_t = false)]
        dry_run: bool,
        /// Skip creating <file>.bak backup before overwriting an existing file
        #[arg(long, default_value_t = false)]
        no_backup: bool,
        /// Preserve existing server entry with the same name instead of updating it
        #[arg(long, default_value_t = false)]
        keep_existing: bool,
        /// Emit structured JSON output
        #[arg(long, default_value_t = false)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum AddonCommands {
    /// List optional tunnel addons and whether binaries are installed
    List,
    /// Download and install an optional tunnel binary (tsbridge | cloudflared | ngrok)
    Install {
        name: String,
    },
    /// Remove a managed tunnel binary and its local state
    Uninstall {
        name: String,
    },
}

fn normalize_workspace(path: PathBuf) -> Result<PathBuf> {
    let canon = path
        .canonicalize()
        .with_context(|| format!("Workspace directory not found: {}", path.display()))?;
    #[cfg(windows)]
    {
        let s = canon.to_string_lossy();
        if let Some(stripped) = s.strip_prefix(r"\\?\") {
            return Ok(PathBuf::from(stripped));
        }
    }
    Ok(canon)
}

fn resolve_auth_tokens(
    admin_token: String,
    mcp_token: Option<String>,
    node_token: Option<String>,
    auto_split_tokens: bool,
) -> (AuthTokens, Option<String>, Option<String>) {
    let mut generated_mcp = None;
    let mut generated_node = None;

    let resolved_mcp = match mcp_token.filter(|s| !s.trim().is_empty()) {
        Some(t) => t,
        None if auto_split_tokens => {
            let t = AuthTokens::generate_role_token("mcp");
            generated_mcp = Some(t.clone());
            t
        }
        None => admin_token.clone(),
    };

    let resolved_node = match node_token.filter(|s| !s.trim().is_empty()) {
        Some(t) => t,
        None if auto_split_tokens => {
            let t = AuthTokens::generate_role_token("node");
            generated_node = Some(t.clone());
            t
        }
        None => admin_token.clone(),
    };

    (
        AuthTokens {
            admin_token,
            mcp_token: resolved_mcp,
            node_token: resolved_node,
        },
        generated_mcp,
        generated_node,
    )
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("info,sqlx=warn,hyper=warn")),
        )
        .init();

    let cli = Cli::parse();

    match cli.command {
        Commands::Local {
            workspace,
            listen,
            token,
            mcp_token,
            node_token,
            auto_split_tokens,
            skills_dir,
            mcp_config,
            enable_desktop,
            tunnel,
            tool_profile,
            browser_bridge_port,
        } => {
            let parsed_profile = ToolProfile::parse(&tool_profile).ok_or_else(|| {
                anyhow!("Invalid --tool-profile '{}': expected 'full' or 'compact'", tool_profile)
            })?;
            let ws = normalize_workspace(workspace)?;
            let (auth, gen_mcp, gen_node) =
                resolve_auth_tokens(token, mcp_token, node_token, auto_split_tokens);
            start_hub(
                "local",
                ws,
                listen,
                auth,
                gen_mcp,
                gen_node,
                skills_dir,
                mcp_config,
                enable_desktop,
                tunnel,
                parsed_profile,
                browser_bridge_port,
            )
            .await?;
        }
        Commands::Hub {
            listen,
            token,
            mcp_token,
            node_token,
            auto_split_tokens,
            skills_dir,
            mcp_config,
            enable_desktop,
            tunnel,
            tool_profile,
            browser_bridge_port,
        } => {
            let parsed_profile = ToolProfile::parse(&tool_profile).ok_or_else(|| {
                anyhow!("Invalid --tool-profile '{}': expected 'full' or 'compact'", tool_profile)
            })?;
            let ws = normalize_workspace(std::env::current_dir()?)?;
            let (auth, gen_mcp, gen_node) =
                resolve_auth_tokens(token, mcp_token, node_token, auto_split_tokens);
            start_hub(
                "hub",
                ws,
                listen,
                auth,
                gen_mcp,
                gen_node,
                skills_dir,
                mcp_config,
                enable_desktop,
                tunnel,
                parsed_profile,
                browser_bridge_port,
            )
            .await?;
        }
        Commands::Node {
            hub,
            hub_fallback,
            id,
            workspace,
            token,
            proxy,
            no_proxy,
            browser_bridge_port,
        } => {
            let resolved_token = token
                .filter(|s| !s.trim().is_empty())
                .or_else(|| {
                    std::env::var("PRAXLINK_TOKEN").or_else(|_| std::env::var("FORGEDOCK_NODE_TOKEN")).or_else(|_| std::env::var("FORGEDOCK_TOKEN"))
                        .ok()
                        .filter(|s| !s.trim().is_empty())
                })
                .ok_or_else(|| {
                    anyhow!(
                        "Missing node token: pass --token or set PRAXLINK_NODE_TOKEN (or PRAXLINK_TOKEN)"
                    )
                })?;
            let ws = normalize_workspace(workspace)?;
            if let Err(e) = fd_tools_desktop::init_desktop_runtime() {
                tracing::warn!("Desktop runtime init warning: {}", e);
            }
            let exe_display = std::env::current_exe()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|_| "unknown".to_string());
            let all_hubs = build_hub_candidates(&hub, &hub_fallback);
            let effective_proxy = resolve_effective_proxy(&hub, proxy.as_deref(), no_proxy);
            println!("PraxLink v{} [node mode]", env!("CARGO_PKG_VERSION"));
            println!("  Node ID   : {}", id);
            println!("  Hub URL   : {}", redact_url_for_log(&hub));
            if all_hubs.len() > 1 {
                let fb_list: Vec<String> = all_hubs[1..]
                    .iter()
                    .map(|u| redact_url_for_log(u))
                    .collect();
                println!("  Fallbacks : {}", fb_list.join(", "));
            }
            if let Some(ref p) = effective_proxy {
                println!("  Proxy     : {}", redact_url_for_log(p));
            } else if no_proxy {
                println!("  Proxy     : disabled (--no-proxy)");
            }
            println!("  PID       : {}", std::process::id());
            println!("  Binary    : {}", exe_display);
            println!("  Workspace : {}", ws.display());
            if browser_bridge_port > 0 {
                println!(
                    "  ExtBridge : ws://127.0.0.1:{}/ws  (token: .praxlink/browser-bridge-token.txt)",
                    browser_bridge_port
                );
            } else {
                println!("  ExtBridge : disabled (--browser-bridge-port 0)");
            }
            println!("Connecting to Hub... (Press Ctrl+C to stop)");
            run_node_loop(RunnerConfig {
                hub_ws_url: hub,
                hub_fallback_urls: hub_fallback,
                node_id: id,
                token: resolved_token,
                workspace_root: ws,
                proxy_url: proxy,
                no_proxy,
                browser_bridge_port,
            })
            .await?;
        }
        Commands::Addon { action } => {
            handle_addon_cli(action).await?;
        }
        Commands::Doctor {
            workspace,
            skills_dir,
            mcp_config,
            hub,
            json,
            strict,
            redact,
        } => {
            doctor::run_doctor(doctor::DoctorOptions {
                workspace,
                skills_dir,
                mcp_config,
                hub_addr: hub,
                json,
                strict,
                redact,
            })?;
        }
        Commands::InstallMcp {
            target,
            path,
            name,
            url,
            token,
            path_auth,
            tool_profile,
            dry_run,
            no_backup,
            keep_existing,
            json,
        } => {
            install_mcp::run_install_mcp(install_mcp::InstallMcpOptions {
                target,
                path,
                name,
                url,
                token,
                path_auth,
                tool_profile,
                dry_run,
                no_backup,
                keep_existing,
                json,
            })?;
        }
    }
    Ok(())
}

async fn handle_addon_cli(action: AddonCommands) -> Result<()> {
    let mgr = AddonManager::new(8765, None, None);
    match action {
        AddonCommands::List => {
            println!("Addons dir: {}", mgr.addons_dir().display());
            println!("Platform  : {}/{}", std::env::consts::OS, std::env::consts::ARCH);
            for kind in AddonKind::ALL {
                match mgr.resolve_binary(kind) {
                    Some((path, src)) => {
                        println!(
                            "  - {:<12} [installed ({})]  {}  ({})",
                            kind.id(),
                            src,
                            path.display(),
                            kind.approx_size_label()
                        );
                    }
                    None => {
                        println!(
                            "  - {:<12} [not installed]  ({})",
                            kind.id(),
                            kind.approx_size_label()
                        );
                    }
                }
            }
        }
        AddonCommands::Install { name } => {
            let kind = AddonKind::parse(&name).ok_or_else(|| {
                anyhow!("Unknown addon '{}'. Expected one of: tsbridge, cloudflared, ngrok", name)
            })?;
            println!(
                "Downloading {} ({}) into {}...",
                kind.display_name(),
                kind.approx_size_label(),
                mgr.addons_dir().display()
            );
            let path = mgr.install(kind).await?;
            println!("Installed {} -> {}", kind.id(), path.display());
        }
        AddonCommands::Uninstall { name } => {
            let kind = AddonKind::parse(&name).ok_or_else(|| {
                anyhow!("Unknown addon '{}'. Expected one of: tsbridge, cloudflared, ngrok", name)
            })?;
            mgr.uninstall(kind).await?;
            println!("Removed managed addon '{}'.", kind.id());
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn start_hub(
    mode: &str,
    workspace_root: PathBuf,
    listen: SocketAddr,
    auth: AuthTokens,
    generated_mcp: Option<String>,
    generated_node: Option<String>,
    skills_dir: PathBuf,
    mcp_config: Option<PathBuf>,
    enable_desktop: bool,
    tunnel: Option<String>,
    tool_profile: ToolProfile,
    browser_bridge_port: u16,
) -> Result<()> {
    if let Err(e) = fd_tools_desktop::init_desktop_runtime() {
        tracing::warn!("Desktop runtime init warning: {}", e);
    }
    let exe_display = std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "unknown".to_string());
    let db_name = if !std::path::Path::new("praxlink.db").exists() && std::path::Path::new("forgedock.db").exists() {
        "forgedock.db"
    } else {
        "praxlink.db"
    };
    let db_display = std::env::current_dir()
        .map(|d| d.join(db_name).display().to_string())
        .unwrap_or_else(|_| db_name.to_string());
    let skills_display = skills_dir.display().to_string();
    let storage = Storage::connect(&format!("sqlite://{}?mode=rwc", db_name))
        .await
        .with_context(|| format!("Failed to initialize SQLite storage ({})", db_name))?;
    let (event_tx, _) = broadcast::channel::<ConsoleEvent>(512);
    let (job_log_tx, mut job_log_rx) = broadcast::channel::<(String, JobOutputLine)>(512);

    let tx_clone = event_tx.clone();
    tokio::spawn(async move {
        while let Ok((job_id, line)) = job_log_rx.recv().await {
            let _ = tx_clone.send(ConsoleEvent::JobLog {
                job_id,
                seq: line.seq,
                stream: line.stream,
                text: line.text,
            });
        }
    });

    let mcp_proxy = McpAggregator::default();

    if let Some(cfg_path) = mcp_config {
        let servers = load_mcp_config(&cfg_path)?;
        for srv in servers {
            let srv_id = srv.id.clone();
            match mcp_proxy.mount(srv).await {
                Ok(()) => tracing::info!("Mounted upstream MCP server '{}'", srv_id),
                Err(e) => tracing::warn!("Failed to mount upstream MCP '{}': {}", srv_id, e),
            }
        }
    }

    if enable_desktop {
        let cfg = UpstreamServerConfig {
            id: "agent_desktop".to_string(),
            command: "agent-desktop".to_string(),
            args: vec!["mcp".to_string()],
            env: HashMap::new(),
        };
        match mcp_proxy.mount(cfg).await {
            Ok(()) => tracing::info!("Mounted external 'agent-desktop mcp' upstream server"),
            Err(e) => tracing::warn!(
                "Could not mount 'agent-desktop mcp' (is agent-desktop installed in PATH?): {}",
                e
            ),
        }
    }

    let mounted = mcp_proxy.mounted_ids().await;
    let is_split = auth.is_split();
    let node_isolated = auth.is_node_isolated();

    let trusted_nodes = storage.list_trusted_nodes().await.unwrap_or_default();
    let bridge_status = if browser_bridge_port > 0 {
        match fd_tools_browser::bridge::start_global_bridge(&workspace_root, browser_bridge_port).await {
            Ok(st) => Some(st),
            Err(e) => {
                tracing::warn!(
                    "Could not start browser extension bridge on port {}: {}",
                    browser_bridge_port,
                    e
                );
                None
            }
        }
    } else {
        None
    };

    let ws_display = workspace_root.display().to_string();
    let addons = AddonManager::new(listen.port(), Some(storage.clone()), Some(event_tx.clone()));
    addons.load_persisted_config().await;
    let state = HubState {
        workspace_root,
        auth,
        storage,
        policy: Arc::new(PolicyEngine::default()),
        jobs: JobManager::new(Some(job_log_tx)),
        nodes: NodeRegistry::default(),
        approvals: ApprovalManager::with_trusted_nodes(trusted_nodes),
        skills: SkillLoader::new(skills_dir),
        mcp_proxy,
        event_tx,
        vision_gate: Arc::new(fd_core::vision::FrameChangeGate::default()),
        killswitch: Arc::new(fd_hub::KillSwitch::default()),
        desktop_locks: Arc::new(fd_hub::DesktopActingLocks::default()),
        addons: addons.clone(),
        pairing: fd_hub::pairing::PairingManager::default(),
        tool_profile,
    };

    let app = build_router(state);
    let listener = tokio::net::TcpListener::bind(listen)
        .await
        .with_context(|| format!("Failed to bind address {} (is the port already in use?)", listen))?;
    addons.set_local_port(listener.local_addr()?.port());

    if let Some(ref tunnel_name) = tunnel {
        let kind = AddonKind::parse(tunnel_name).ok_or_else(|| {
            anyhow!(
                "Unknown --tunnel '{}'. Expected one of: tsbridge, cloudflared, ngrok",
                tunnel_name
            )
        })?;
        let mgr_bg = addons.clone();
        tokio::spawn(async move {
            if mgr_bg.resolve_binary(kind).is_none() {
                tracing::info!("Tunnel '{}' not installed yet, downloading on demand...", kind.id());
                if let Err(e) = mgr_bg.install(kind).await {
                    tracing::error!("Failed downloading tunnel '{}': {}", kind.id(), e);
                    return;
                }
            }
            match mgr_bg.start(kind).await {
                Ok(AddonStatus::Running { public_url }) => {
                    tracing::info!("Tunnel '{}' online: {}", kind.id(), public_url);
                }
                Ok(AddonStatus::AuthRequired { login_url }) => {
                    tracing::warn!("Tunnel '{}' requires login: {}", kind.id(), login_url);
                }
                Ok(AddonStatus::Error { message }) => {
                    tracing::error!("Tunnel '{}' failed: {}", kind.id(), message);
                }
                Ok(other) => {
                    tracing::info!("Tunnel '{}' status: {:?}", kind.id(), other);
                }
                Err(e) => {
                    tracing::error!("Tunnel '{}' start error: {}", kind.id(), e);
                }
            }
        });
    }

    println!("============================================================");
    println!(
        "  PraxLink v{} ({} mode) is running!",
        env!("CARGO_PKG_VERSION"),
        mode
    );
    println!("  Console   : http://{}/", listen);
    println!("  Health    : http://{}/health", listen);
    println!("  MCP URL   : http://{}/mcp  (Bearer Header)", listen);
    println!("  MCP Web   : http://{}/mcp/<MCP_TOKEN>  (Path Auth)", listen);
    println!("  Profile   : {}  (override per request via ?tool_profile=compact|full)", tool_profile);
    if let Some(ref br) = bridge_status {
        println!(
            "  ExtBridge : {}  (token: {})",
            br.ws_url.as_deref().unwrap_or("loopback"),
            br.token_path.as_deref().unwrap_or(".praxlink/browser-bridge-token.txt")
        );
    } else if browser_bridge_port == 0 {
        println!("  ExtBridge : disabled (--browser-bridge-port 0)");
    }
    if node_isolated {
        println!("  Auth Mode : Role-Isolated (Nodes cannot access /mcp or /api/*)");
    } else if is_split {
        println!("  Auth Mode : Partial Role Split (check --node-token & --mcp-token)");
    } else {
        println!("  Auth Mode : Legacy Single-Token (use --node-token or --auto-split-tokens to isolate nodes)");
    }
    if let Some(t) = generated_mcp {
        println!("  MCP Token : {}  (auto-generated, /mcp only)", t);
    }
    if let Some(t) = generated_node {
        println!("  Node Token: {}  (auto-generated, /ws/node only)", t);
    }
    println!("  PID       : {}", std::process::id());
    println!("  Binary    : {}", exe_display);
    println!("  Database  : {}", db_display);
    println!("  Skills    : {}", skills_display);
    println!("  Workspace : {}", ws_display);
    if fd_tools_desktop::is_embedded() {
        println!("  Desktop   : Built-in Accessibility Tree (8 desktop_* tools)");
    }
    if !mounted.is_empty() {
        println!("  Upstream  : {}", mounted.join(", "));
    }
    println!("  Press Ctrl+C to stop.");
    println!("============================================================");

    tracing::info!("Server ready on http://{}", listen);
    let addons_shutdown = addons.clone();
    axum::serve(listener, app.into_make_service_with_connect_info::<std::net::SocketAddr>())
        .with_graceful_shutdown(async move {
            let _ = tokio::signal::ctrl_c().await;
            tracing::info!("Shutting down PraxLink and stopping active tunnel addons...");
            addons_shutdown.stop_all().await;
        })
        .await?;
    Ok(())
}
