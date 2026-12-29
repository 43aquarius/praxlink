use anyhow::{bail, Result};
use fd_hub::addons::{AddonKind, AddonManager};
use fd_mcp_proxy::upstream::load_mcp_config;
use regex::{Captures, Regex};
use serde_json::{json, Value};
use std::sync::OnceLock;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckStatus {
    Ok,
    Info,
    Warn,
    Fail,
}

impl CheckStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Info => "info",
            Self::Warn => "warn",
            Self::Fail => "fail",
        }
    }

    fn tag(self) -> &'static str {
        match self {
            Self::Ok => "OK  ",
            Self::Info => "INFO",
            Self::Warn => "WARN",
            Self::Fail => "FAIL",
        }
    }
}

#[derive(Debug, Clone)]
pub struct CheckItem {
    pub id: &'static str,
    pub category: &'static str,
    pub status: CheckStatus,
    pub message: String,
    pub detail: Option<String>,
    pub hint: Option<String>,
}

impl CheckItem {
    fn new(
        id: &'static str,
        category: &'static str,
        status: CheckStatus,
        message: impl Into<String>,
    ) -> Self {
        Self {
            id,
            category,
            status,
            message: message.into(),
            detail: None,
            hint: None,
        }
    }

    fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    fn with_hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    fn to_json(&self) -> Value {
        let mut obj = json!({
            "id": self.id,
            "category": self.category,
            "status": self.status.as_str(),
            "message": self.message,
        });
        if let Some(ref d) = self.detail {
            obj["detail"] = json!(d);
        }
        if let Some(ref h) = self.hint {
            obj["hint"] = json!(h);
        }
        obj
    }
}

pub struct DoctorOptions {
    pub workspace: PathBuf,
    pub skills_dir: PathBuf,
    pub mcp_config: Option<PathBuf>,
    pub hub_addr: Option<String>,
    pub json: bool,
    pub strict: bool,
    pub redact: bool,
}

fn is_safe_public_host(host: &str) -> bool {
    let lower = host.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "localhost"
            | "127.0.0.1"
            | "0.0.0.0"
            | "::1"
            | "github.com"
            | "api.github.com"
            | "raw.githubusercontent.com"
            | "example.com"
            | "<redacted-ip>"
            | "<redacted-host>"
    )
}

pub fn redact_text(input: &str) -> String {
    let mut out = input.to_string();

    for env_key in ["HOME", "USERPROFILE"] {
        if let Ok(home) = std::env::var(env_key) {
            let trimmed = home.trim_end_matches(['/', '\\']);
            if trimmed.len() >= 3 {
                out = out.replace(trimmed, "~");
                let fwd = trimmed.replace('\\', "/");
                if fwd != trimmed {
                    out = out.replace(&fwd, "~");
                }
            }
        }
    }

    static RE_HOME_UNIX: OnceLock<Regex> = OnceLock::new();
    let re_home_unix = RE_HOME_UNIX.get_or_init(|| {
        Regex::new(r#"/(?:Users|home)/[^/\s"':,;]+"#).expect("valid unix home regex")
    });
    out = re_home_unix.replace_all(&out, "~").into_owned();

    static RE_HOME_WIN: OnceLock<Regex> = OnceLock::new();
    let re_home_win = RE_HOME_WIN.get_or_init(|| {
        Regex::new(r#"[A-Za-z]:[\\/]Users[\\/][^\\/\s"':,;]+"#).expect("valid win home regex")
    });
    out = re_home_win.replace_all(&out, "~").into_owned();

    static RE_URL_CREDS: OnceLock<Regex> = OnceLock::new();
    let re_url_creds = RE_URL_CREDS.get_or_init(|| {
        Regex::new(r"(?i)(https?|wss?|socks5h?)://[^/\s@]+@").expect("valid url creds regex")
    });
    out = re_url_creds.replace_all(&out, "$1://***@").into_owned();

    static RE_QUERY_SECRET: OnceLock<Regex> = OnceLock::new();
    let re_query_secret = RE_QUERY_SECRET.get_or_init(|| {
        Regex::new(r#"(?i)([?&](?:token|access_token|api_key|key|secret)=)[^&\s"'#]+"#)
            .expect("valid query secret regex")
    });
    out = re_query_secret
        .replace_all(&out, "${1}[REDACTED]")
        .into_owned();

    static RE_BEARER: OnceLock<Regex> = OnceLock::new();
    let re_bearer = RE_BEARER.get_or_init(|| {
        Regex::new(r"(?i)(Bearer\s+)[A-Za-z0-9._\-+/=]+").expect("valid bearer regex")
    });
    out = re_bearer
        .replace_all(&out, "${1}[REDACTED]")
        .into_owned();

    static RE_IPV4: OnceLock<Regex> = OnceLock::new();
    let re_ipv4 = RE_IPV4.get_or_init(|| {
        Regex::new(r"\b(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})\b").expect("valid ipv4 regex")
    });
    out = re_ipv4
        .replace_all(&out, |caps: &Captures| {
            let full = &caps[0];
            if full == "127.0.0.1" || full == "0.0.0.0" {
                return full.to_string();
            }
            let valid_octets = (1..=4).all(|i| caps[i].parse::<u8>().is_ok());
            if valid_octets {
                "<redacted-ip>".to_string()
            } else {
                full.to_string()
            }
        })
        .into_owned();

    static RE_URL_HOST: OnceLock<Regex> = OnceLock::new();
    let re_url_host = RE_URL_HOST.get_or_init(|| {
        Regex::new(r"(?i)(https?|wss?|socks5h?)://(\*\*\*@)?([A-Za-z0-9.<>-]+)(:\d+)?")
            .expect("valid url host regex")
    });
    out = re_url_host
        .replace_all(&out, |caps: &Captures| {
            let scheme = &caps[1];
            let creds = caps.get(2).map(|m| m.as_str()).unwrap_or("");
            let host = &caps[3];
            let port = caps.get(4).map(|m| m.as_str()).unwrap_or("");
            if is_safe_public_host(host) {
                caps[0].to_string()
            } else {
                format!("{}://{}<redacted-host>{}", scheme, creds, port)
            }
        })
        .into_owned();

    static RE_HOST_PORT: OnceLock<Regex> = OnceLock::new();
    let re_host_port = RE_HOST_PORT.get_or_init(|| {
        Regex::new(r"\b([A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)*\.[A-Za-z]{2,}):(\d{1,5})\b")
            .expect("valid host:port regex")
    });
    out = re_host_port
        .replace_all(&out, |caps: &Captures| {
            let host = &caps[1];
            let port = &caps[2];
            if is_safe_public_host(host) {
                caps[0].to_string()
            } else {
                format!("<redacted-host>:{}", port)
            }
        })
        .into_owned();

    out
}

fn redact_check_item(mut item: CheckItem) -> CheckItem {
    item.message = redact_text(&item.message);
    item.detail = item.detail.map(|d| redact_text(&d));
    item.hint = item.hint.map(|h| redact_text(&h));
    item
}

fn find_in_path(bin: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    #[cfg(windows)]
    let exts: Vec<String> = std::env::var("PATHEXT")
        .unwrap_or_else(|_| ".EXE;.CMD;.BAT;.COM".to_string())
        .split(';')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();

    for dir in std::env::split_paths(&path_var) {
        let direct = dir.join(bin);
        if direct.is_file() {
            return Some(direct);
        }
        #[cfg(windows)]
        {
            if Path::new(bin).extension().is_none() {
                for ext in &exts {
                    let cand = dir.join(format!("{}{}", bin, ext));
                    if cand.is_file() {
                        return Some(cand);
                    }
                    let cand_lower = dir.join(format!("{}{}", bin, ext.to_ascii_lowercase()));
                    if cand_lower.is_file() {
                        return Some(cand_lower);
                    }
                }
            }
        }
    }
    None
}

fn normalize_display_path(path: &Path) -> String {
    let s = path.display().to_string();
    #[cfg(windows)]
    {
        if let Some(stripped) = s.strip_prefix(r"\\?\") {
            return stripped.to_string();
        }
    }
    s
}

fn parse_host_port(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let without_scheme = trimmed
        .strip_prefix("http://")
        .or_else(|| trimmed.strip_prefix("https://"))
        .or_else(|| trimmed.strip_prefix("ws://"))
        .or_else(|| trimmed.strip_prefix("wss://"))
        .unwrap_or(trimmed);
    let authority = without_scheme.split('/').next()?.trim();
    if authority.is_empty() {
        return None;
    }
    if authority.contains(':') {
        Some(authority.to_string())
    } else {
        Some(format!("{}:8765", authority))
    }
}

fn probe_hub_health(raw_addr: &str) -> Result<String, String> {
    let trimmed = raw_addr.trim();
    if trimmed.starts_with("https://") || trimmed.starts_with("wss://") {
        return Err("TLS endpoint probe skipped (use HTTP/local address or curl for HTTPS/WSS)".to_string());
    }
    let host_port = parse_host_port(trimmed)
        .ok_or_else(|| format!("Invalid hub address '{}'", raw_addr))?;
    let addrs: Vec<SocketAddr> = host_port
        .to_socket_addrs()
        .map_err(|e| format!("DNS/address resolve failed for '{}': {}", host_port, e))?
        .collect();
    let Some(&addr) = addrs.first() else {
        return Err(format!("No socket address resolved for '{}'", host_port));
    };
    let timeout = Duration::from_millis(600);
    let mut stream = TcpStream::connect_timeout(&addr, timeout)
        .map_err(|e| format!("Could not connect to {}: {}", addr, e))?;
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));
    let req = format!(
        "GET /health HTTP/1.0\r\nHost: {}\r\nConnection: close\r\n\r\n",
        host_port
    );
    stream
        .write_all(req.as_bytes())
        .map_err(|e| format!("Write failed to {}: {}", addr, e))?;
    let mut buf = [0u8; 512];
    let n = stream
        .read(&mut buf)
        .map_err(|e| format!("Read failed from {}: {}", addr, e))?;
    let resp = String::from_utf8_lossy(&buf[..n]);
    let status_line = resp.lines().next().unwrap_or("").trim().to_string();
    if status_line.contains(" 200 ") || status_line.ends_with(" 200") {
        Ok(format!("Reachable ({})", status_line))
    } else if status_line.is_empty() {
        Err("Empty response from /health".to_string())
    } else {
        Err(format!("Unexpected response: {}", status_line))
    }
}

fn check_env_var_present(name: &str) -> bool {
    std::env::var(name)
        .map(|v| !v.trim().is_empty())
        .unwrap_or(false)
}

fn count_skill_files(dir: &Path) -> usize {
    let mut count = 0usize;
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_file() {
            if p.extension()
                .and_then(|e| e.to_str())
                .map(|e| e.eq_ignore_ascii_case("md"))
                .unwrap_or(false)
            {
                count += 1;
            }
        } else if p.is_dir() && p.join("SKILL.md").is_file() {
            count += 1;
        }
    }
    count
}

fn run_checks(opts: &DoctorOptions) -> Vec<CheckItem> {
    let mut items = Vec::new();

    // 1. Runtime & binary info
    let exe = std::env::current_exe()
        .map(|p| normalize_display_path(&p))
        .unwrap_or_else(|_| "unknown".to_string());
    items.push(
        CheckItem::new(
            "runtime.version",
            "runtime",
            CheckStatus::Ok,
            format!(
                "PraxLink v{} ({}/{})",
                env!("CARGO_PKG_VERSION"),
                std::env::consts::OS,
                std::env::consts::ARCH
            ),
        )
        .with_detail(format!("binary={}", exe)),
    );

    let embedded = fd_tools_desktop::is_embedded();
    if embedded {
        match fd_tools_desktop::init_desktop_runtime() {
            Ok(()) => items.push(CheckItem::new(
                "desktop.runtime",
                "desktop",
                CheckStatus::Ok,
                "Embedded desktop accessibility runtime initialized",
            )),
            Err(e) => items.push(
                CheckItem::new(
                    "desktop.runtime",
                    "desktop",
                    CheckStatus::Warn,
                    format!("Desktop runtime init warning: {}", e),
                )
                .with_hint("Run in an interactive desktop session if desktop_* GUI automation is needed"),
            ),
        }
    } else {
        items.push(CheckItem::new(
            "desktop.runtime",
            "desktop",
            CheckStatus::Info,
            "Built without embedded-desktop feature",
        ));
    }

    // 2. Workspace check
    if !opts.workspace.exists() {
        items.push(
            CheckItem::new(
                "paths.workspace",
                "paths",
                CheckStatus::Fail,
                format!("Workspace does not exist: {}", opts.workspace.display()),
            )
            .with_hint("Pass an existing directory with --workspace <PATH>"),
        );
    } else if !opts.workspace.is_dir() {
        items.push(CheckItem::new(
            "paths.workspace",
            "paths",
            CheckStatus::Fail,
            format!("Workspace path is not a directory: {}", opts.workspace.display()),
        ));
    } else {
        let canon = opts
            .workspace
            .canonicalize()
            .map(|p| normalize_display_path(&p))
            .unwrap_or_else(|_| normalize_display_path(&opts.workspace));
        match std::fs::read_dir(&opts.workspace) {
            Ok(_) => items.push(
                CheckItem::new(
                    "paths.workspace",
                    "paths",
                    CheckStatus::Ok,
                    "Workspace directory is accessible",
                )
                .with_detail(canon),
            ),
            Err(e) => items.push(
                CheckItem::new(
                    "paths.workspace",
                    "paths",
                    CheckStatus::Fail,
                    format!("Workspace directory is not readable: {}", e),
                )
                .with_detail(canon),
            ),
        }
    }

    // 3. Database path check
    let db_primary = Path::new("praxlink.db");
    let db_legacy = Path::new("forgedock.db");
    if db_primary.is_file() {
        let size = std::fs::metadata(db_primary).map(|m| m.len()).unwrap_or(0);
        items.push(
            CheckItem::new(
                "storage.database",
                "storage",
                CheckStatus::Ok,
                format!("SQLite database found ({} bytes)", size),
            )
            .with_detail(
                db_primary
                    .canonicalize()
                    .map(|p| normalize_display_path(&p))
                    .unwrap_or_else(|_| "praxlink.db".to_string()),
            ),
        );
    } else if db_legacy.is_file() {
        let size = std::fs::metadata(db_legacy).map(|m| m.len()).unwrap_or(0);
        items.push(
            CheckItem::new(
                "storage.database",
                "storage",
                CheckStatus::Warn,
                format!("Legacy database forgedock.db found ({} bytes)", size),
            )
            .with_hint("Will continue to be used as fallback when praxlink.db is absent"),
        );
    } else {
        items.push(CheckItem::new(
            "storage.database",
            "storage",
            CheckStatus::Info,
            "No local praxlink.db yet (will be created on Hub startup)",
        ));
    }

    // 4. Skills directory check
    if opts.skills_dir.is_dir() {
        let skill_count = count_skill_files(&opts.skills_dir);
        items.push(
            CheckItem::new(
                "paths.skills_dir",
                "paths",
                CheckStatus::Ok,
                format!("Skills directory found ({} skill doc(s))", skill_count),
            )
            .with_detail(normalize_display_path(&opts.skills_dir)),
        );
    } else if opts.skills_dir.exists() {
        items.push(CheckItem::new(
            "paths.skills_dir",
            "paths",
            CheckStatus::Warn,
            format!(
                "Skills path exists but is not a directory: {}",
                opts.skills_dir.display()
            ),
        ));
    } else {
        items.push(
            CheckItem::new(
                "paths.skills_dir",
                "paths",
                CheckStatus::Info,
                format!(
                    "Skills directory not found: {}",
                    opts.skills_dir.display()
                ),
            )
            .with_hint("Optional; create it or pass --skills-dir to load custom skills"),
        );
    }

    // 5. Upstream MCP config check
    let candidate_cfg = opts.mcp_config.clone().or_else(|| {
        let p1 = opts.workspace.join(".praxlink").join("mcp.json");
        if p1.is_file() {
            return Some(p1);
        }
        let p2 = opts.workspace.join("mcp.json");
        if p2.is_file() {
            return Some(p2);
        }
        None
    });
    if let Some(cfg_path) = candidate_cfg {
        match load_mcp_config(&cfg_path) {
            Ok(servers) => items.push(
                CheckItem::new(
                    "config.mcp",
                    "config",
                    CheckStatus::Ok,
                    format!("Upstream MCP config valid ({} server(s))", servers.len()),
                )
                .with_detail(normalize_display_path(&cfg_path)),
            ),
            Err(e) => items.push(
                CheckItem::new(
                    "config.mcp",
                    "config",
                    CheckStatus::Fail,
                    format!("Invalid upstream MCP config: {}", e),
                )
                .with_detail(normalize_display_path(&cfg_path)),
            ),
        }
    } else {
        items.push(CheckItem::new(
            "config.mcp",
            "config",
            CheckStatus::Info,
            "No upstream mcp.json configured",
        ));
    }

    // 6. Auth environment variables (presence only, never leak values)
    let has_admin = check_env_var_present("PRAXLINK_TOKEN");
    let has_mcp = check_env_var_present("PRAXLINK_MCP_TOKEN");
    let has_node = check_env_var_present("PRAXLINK_NODE_TOKEN");
    let has_legacy = check_env_var_present("FORGEDOCK_TOKEN")
        || check_env_var_present("FORGEDOCK_NODE_TOKEN");
    if has_admin || has_mcp || has_node {
        let mut set_vars = Vec::new();
        if has_admin {
            set_vars.push("PRAXLINK_TOKEN");
        }
        if has_mcp {
            set_vars.push("PRAXLINK_MCP_TOKEN");
        }
        if has_node {
            set_vars.push("PRAXLINK_NODE_TOKEN");
        }
        items.push(
            CheckItem::new(
                "config.env_tokens",
                "config",
                CheckStatus::Ok,
                format!("Auth env configured: {}", set_vars.join(", ")),
            )
            .with_hint(if !has_mcp || !has_node {
                "Consider setting PRAXLINK_MCP_TOKEN and PRAXLINK_NODE_TOKEN (or --auto-split-tokens) for role isolation"
            } else {
                "Role-scoped auth environment variables are set"
            }),
        );
    } else if has_legacy {
        items.push(
            CheckItem::new(
                "config.env_tokens",
                "config",
                CheckStatus::Warn,
                "Only legacy FORGEDOCK_* token env vars are set",
            )
            .with_hint("Migrate to PRAXLINK_TOKEN / PRAXLINK_MCP_TOKEN / PRAXLINK_NODE_TOKEN"),
        );
    } else {
        items.push(
            CheckItem::new(
                "config.env_tokens",
                "config",
                CheckStatus::Info,
                "No PRAXLINK_* token env vars set (CLI flags/defaults will apply)",
            ),
        );
    }

    // 7. Managed optional tunnel addons
    let mgr = AddonManager::new(8765, None, None);
    let addons_dir = normalize_display_path(mgr.addons_dir());
    let mut installed_addons = Vec::new();
    let mut missing_addons = Vec::new();
    for kind in AddonKind::ALL {
        match mgr.resolve_binary(kind) {
            Some((path, src)) => {
                installed_addons.push(format!("{} ({}: {})", kind.id(), src, path.display()));
            }
            None => missing_addons.push(kind.id()),
        }
    }
    if installed_addons.is_empty() {
        items.push(
            CheckItem::new(
                "addons.tunnels",
                "addons",
                CheckStatus::Info,
                "No optional tunnel addons installed",
            )
            .with_detail(format!("dir={}", addons_dir))
            .with_hint("Optional: install via `praxlink addon install <tsbridge|cloudflared|ngrok>`"),
        );
    } else {
        items.push(
            CheckItem::new(
                "addons.tunnels",
                "addons",
                CheckStatus::Ok,
                format!("{} tunnel addon(s) available", installed_addons.len()),
            )
            .with_detail(format!(
                "dir={} | installed={} | missing={}",
                addons_dir,
                installed_addons.join("; "),
                if missing_addons.is_empty() {
                    "none".to_string()
                } else {
                    missing_addons.join(", ")
                }
            )),
        );
    }

    // 8. Optional external CLI tools on PATH
    let optional_bins = [
        ("git", "git_status_diff / diff workbench"),
        ("docker", "ops_docker_ps / container management"),
        ("agent-desktop", "optional external MCP desktop backend"),
    ];
    for (bin, purpose) in optional_bins {
        match find_in_path(bin) {
            Some(path) => items.push(
                CheckItem::new(
                    match bin {
                        "git" => "deps.git",
                        "docker" => "deps.docker",
                        _ => "deps.agent_desktop",
                    },
                    "dependencies",
                    CheckStatus::Ok,
                    format!("Found '{}' on PATH ({})", bin, purpose),
                )
                .with_detail(normalize_display_path(&path)),
            ),
            None => items.push(CheckItem::new(
                match bin {
                    "git" => "deps.git",
                    "docker" => "deps.docker",
                    _ => "deps.agent_desktop",
                },
                "dependencies",
                CheckStatus::Info,
                format!("Optional tool '{}' not found on PATH ({})", bin, purpose),
            )),
        }
    }

    // 9. Hub health probe (non-fatal when offline)
    let probe_target = opts
        .hub_addr
        .as_deref()
        .unwrap_or("127.0.0.1:8765");
    match probe_hub_health(probe_target) {
        Ok(msg) => items.push(
            CheckItem::new("hub.health", "node", CheckStatus::Ok, msg)
                .with_detail(probe_target),
        ),
        Err(err) => items.push(
            CheckItem::new(
                "hub.health",
                "node",
                if opts.hub_addr.is_some() {
                    CheckStatus::Warn
                } else {
                    CheckStatus::Info
                },
                format!("Hub not reachable at {}", probe_target),
            )
            .with_detail(err)
            .with_hint("Start with `praxlink local` or `praxlink hub`"),
        ),
    }

    items
}

pub fn run_doctor(opts: DoctorOptions) -> Result<()> {
    let mut checks = run_checks(&opts);
    if opts.redact {
        checks = checks.into_iter().map(redact_check_item).collect();
    }
    let mut ok_count = 0usize;
    let mut info_count = 0usize;
    let mut warn_count = 0usize;
    let mut fail_count = 0usize;
    for c in &checks {
        match c.status {
            CheckStatus::Ok => ok_count += 1,
            CheckStatus::Info => info_count += 1,
            CheckStatus::Warn => warn_count += 1,
            CheckStatus::Fail => fail_count += 1,
        }
    }

    let overall = if fail_count > 0 {
        "fail"
    } else if warn_count > 0 {
        "warn"
    } else {
        "ok"
    };

    if opts.json {
        let report = json!({
            "version": env!("CARGO_PKG_VERSION"),
            "platform": format!("{}/{}", std::env::consts::OS, std::env::consts::ARCH),
            "redacted": opts.redact,
            "status": overall,
            "summary": {
                "ok": ok_count,
                "info": info_count,
                "warn": warn_count,
                "fail": fail_count,
            },
            "checks": checks.iter().map(|c| c.to_json()).collect::<Vec<_>>(),
        });
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        println!(
            "PraxLink Doctor v{} ({}/{}){}",
            env!("CARGO_PKG_VERSION"),
            std::env::consts::OS,
            std::env::consts::ARCH,
            if opts.redact { " [redacted]" } else { "" }
        );
        println!("------------------------------------------------------------");
        for c in &checks {
            println!("[{}] {:<20} {}", c.status.tag(), c.id, c.message);
            if let Some(ref d) = c.detail {
                println!("       detail: {}", d);
            }
            if let Some(ref h) = c.hint {
                println!("       hint  : {}", h);
            }
        }
        println!("------------------------------------------------------------");
        println!(
            "Result: {} (ok={}, info={}, warn={}, fail={})",
            overall.to_uppercase(),
            ok_count,
            info_count,
            warn_count,
            fail_count
        );
    }

    if fail_count > 0 || (opts.strict && warn_count > 0) {
        bail!(
            "Doctor check reported status '{}' (warn={}, fail={})",
            overall,
            warn_count,
            fail_count
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_redact_paths_hosts_ips_and_tokens() {
        let unix = redact_text("binary=/home/alice/tools/praxlink");
        assert_eq!(unix, "binary=~/tools/praxlink");

        let win = redact_text(r"C:\Users\Bob\Projects\praxlink.exe");
        assert_eq!(win, r"~\Projects\praxlink.exe");

        let url = redact_text("wss://my-private-hub.corp.net:8765/ws/node?token=sec_12345");
        assert_eq!(url, "wss://<redacted-host>:8765/ws/node?token=[REDACTED]");

        let host_port = redact_text("Hub not reachable at private.myhome.cc:8765 (192.168.1.42)");
        assert_eq!(
            host_port,
            "Hub not reachable at <redacted-host>:8765 (<redacted-ip>)"
        );

        let local = redact_text("Hub reachable at http://127.0.0.1:8765/health (localhost)");
        assert_eq!(
            local,
            "Hub reachable at http://127.0.0.1:8765/health (localhost)"
        );

        let auth = redact_text("Authorization: Bearer abcDEF_123 proxy=http://u:p@10.0.0.2:7897");
        assert_eq!(
            auth,
            "Authorization: Bearer [REDACTED] proxy=http://***@<redacted-ip>:7897"
        );
    }
}
