use anyhow::{anyhow, bail, Context, Result};
use base64::Engine;
use fd_core::resolve_safe_path;
use fd_protocol::MeshFrame;
use fd_tools_dev::job::JobManager;
use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use std::{
    net::{Ipv4Addr, Ipv6Addr},
    path::PathBuf,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::{mpsc, oneshot},
};
use tokio_tungstenite::{
    client_async_tls, connect_async, tungstenite::Message, MaybeTlsStream, WebSocketStream,
};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_HTTP_PROXY_HEADER_BYTES: usize = 8192;

#[derive(Debug, Clone)]
pub struct RunnerConfig {
    pub hub_ws_url: String,
    pub hub_fallback_urls: Vec<String>,
    pub node_id: String,
    pub token: String,
    pub workspace_root: PathBuf,
    pub proxy_url: Option<String>,
    pub no_proxy: bool,
    pub browser_bridge_port: u16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct WsTarget {
    scheme: String,
    host: String,
    port: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProxyKind {
    HttpConnect,
    Socks5,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ProxyEndpoint {
    kind: ProxyKind,
    host: String,
    port: u16,
    auth: Option<(String, String)>,
}

type RunnerWsStream = WebSocketStream<MaybeTlsStream<TcpStream>>;

fn percent_encode_query(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for b in input.bytes() {
        let unreserved = b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~');
        if unreserved {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

pub fn build_hub_candidates(primary: &str, fallbacks: &[String]) -> Vec<String> {
    let mut list = Vec::new();
    for raw in std::iter::once(primary).chain(fallbacks.iter().map(|s| s.as_str())) {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !list.iter().any(|existing: &String| existing == trimmed) {
            list.push(trimmed.to_string());
        }
    }
    list
}

fn build_node_ws_url(base: &str, node_id: &str, token: &str) -> String {
    let sep = if base.contains('?') { '&' } else { '?' };
    format!(
        "{}{}node_id={}&os={}&arch={}&token={}",
        base,
        sep,
        percent_encode_query(node_id),
        std::env::consts::OS,
        std::env::consts::ARCH,
        percent_encode_query(token),
    )
}

/// Mask credentials (userinfo@ and token=... query params) before printing or logging a URL.
pub fn redact_url_for_log(raw: &str) -> String {
    let mut s = raw.to_string();
    if let Some(scheme_pos) = s.find("://") {
        let after_scheme = scheme_pos + 3;
        let path_start = s[after_scheme..]
            .find(['/', '?', '#'])
            .map(|i| after_scheme + i)
            .unwrap_or(s.len());
        if let Some(at_rel) = s[after_scheme..path_start].rfind('@') {
            let at_abs = after_scheme + at_rel;
            s.replace_range(after_scheme..at_abs, "***");
        }
    }
    if let Some(qpos) = s.find('?') {
        let (base, query_and_frag) = s.split_at(qpos + 1);
        let (query, frag) = match query_and_frag.find('#') {
            Some(f) => (&query_and_frag[..f], &query_and_frag[f..]),
            None => (query_and_frag, ""),
        };
        let redacted_query: Vec<String> = query
            .split('&')
            .map(|part| {
                if let Some((k, _)) = part.split_once('=') {
                    if k.eq_ignore_ascii_case("token")
                        || k.eq_ignore_ascii_case("access_token")
                        || k.eq_ignore_ascii_case("api_key")
                    {
                        return format!("{}=***", k);
                    }
                }
                part.to_string()
            })
            .collect();
        return format!("{}{}{}", base, redacted_query.join("&"), frag);
    }
    s
}

fn split_host_port(authority: &str, default_port: u16) -> Result<(String, u16)> {
    let auth = authority.trim();
    if auth.is_empty() {
        bail!("Empty host in authority");
    }
    if let Some(rest) = auth.strip_prefix('[') {
        let end = rest
            .find(']')
            .ok_or_else(|| anyhow!("Unclosed IPv6 bracket in '{}'", auth))?;
        let host = rest[..end].trim();
        if host.is_empty() {
            bail!("Empty IPv6 host in '{}'", auth);
        }
        let after = &rest[end + 1..];
        let port = if let Some(port_str) = after.strip_prefix(':') {
            port_str
                .parse::<u16>()
                .with_context(|| format!("Invalid port '{}' in '{}'", port_str, auth))?
        } else if after.is_empty() {
            default_port
        } else {
            bail!("Unexpected trailing characters in '{}'", auth);
        };
        return Ok((host.to_string(), port));
    }

    if let Some((host, port_str)) = auth.rsplit_once(':') {
        let host = host.trim();
        if host.is_empty() {
            bail!("Empty host in '{}'", auth);
        }
        let port = port_str
            .parse::<u16>()
            .with_context(|| format!("Invalid port '{}' in '{}'", port_str, auth))?;
        Ok((host.to_string(), port))
    } else {
        Ok((auth.to_string(), default_port))
    }
}

fn parse_ws_target(raw: &str) -> Result<WsTarget> {
    let trimmed = raw.trim();
    let (scheme, default_port, rest) = if let Some(r) = trimmed.strip_prefix("wss://") {
        ("wss", 443u16, r)
    } else if let Some(r) = trimmed.strip_prefix("ws://") {
        ("ws", 80u16, r)
    } else {
        bail!(
            "Unsupported Hub URL scheme '{}' (expected ws or wss)",
            redact_url_for_log(trimmed)
        );
    };

    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host_port = authority
        .rsplit_once('@')
        .map(|(_, hp)| hp)
        .unwrap_or(authority);
    let (host, port) = split_host_port(host_port, default_port)?;
    Ok(WsTarget {
        scheme: scheme.to_string(),
        host,
        port,
    })
}

fn parse_proxy_endpoint(raw: &str) -> Result<ProxyEndpoint> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("Proxy URL is empty");
    }

    let (kind, default_port, rest) = if let Some(r) = trimmed.strip_prefix("http://") {
        (ProxyKind::HttpConnect, 8080u16, r)
    } else if let Some(r) = trimmed.strip_prefix("socks5h://") {
        (ProxyKind::Socks5, 1080u16, r)
    } else if let Some(r) = trimmed.strip_prefix("socks5://") {
        (ProxyKind::Socks5, 1080u16, r)
    } else if trimmed.starts_with("https://") {
        bail!(
            "HTTPS proxy (TLS-to-proxy) is not supported; use http, socks5, or socks5h proxy URL"
        );
    } else if trimmed.contains("://") {
        bail!(
            "Unsupported proxy scheme in '{}' (supported: http, socks5, socks5h)",
            redact_url_for_log(trimmed)
        );
    } else {
        (ProxyKind::HttpConnect, 8080u16, trimmed)
    };

    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let (auth, host_port) = match authority.rsplit_once('@') {
        Some((creds, hp)) => {
            let (u, p) = creds.split_once(':').unwrap_or((creds, ""));
            (Some((u.to_string(), p.to_string())), hp)
        }
        None => (None, authority),
    };
    let (host, port) = split_host_port(host_port, default_port)?;
    Ok(ProxyEndpoint {
        kind,
        host,
        port,
        auth,
    })
}

fn matches_no_proxy(host: &str, port: u16, no_proxy_raw: &str) -> bool {
    let target_host = host.trim().to_ascii_lowercase();
    for entry in no_proxy_raw.split(',') {
        let rule = entry.trim().to_ascii_lowercase();
        if rule.is_empty() {
            continue;
        }
        if rule == "*" {
            return true;
        }
        let (rule_host, rule_port) = if let Some(rest) = rule.strip_prefix('[') {
            if let Some(end) = rest.find(']') {
                let h = &rest[..end];
                let p = rest[end + 1..]
                    .strip_prefix(':')
                    .and_then(|s| s.parse::<u16>().ok());
                (h, p)
            } else {
                (rule.as_str(), None)
            }
        } else if let Some((h, p_str)) = rule.rsplit_once(':') {
            match p_str.parse::<u16>() {
                Ok(p) => (h, Some(p)),
                Err(_) => (rule.as_str(), None),
            }
        } else {
            (rule.as_str(), None)
        };

        if let Some(rp) = rule_port {
            if rp != port {
                continue;
            }
        }
        let normalized = rule_host.trim_start_matches('.');
        if normalized.is_empty() {
            continue;
        }
        if target_host == normalized || target_host.ends_with(&format!(".{}", normalized)) {
            return true;
        }
    }
    false
}

fn first_non_empty_env(keys: &[&str]) -> Option<String> {
    for k in keys {
        if let Ok(v) = std::env::var(k) {
            let t = v.trim();
            if !t.is_empty() {
                return Some(t.to_string());
            }
        }
    }
    None
}

/// Resolve the effective proxy URL for a given Hub WebSocket URL, honoring CLI flags and env vars.
pub fn resolve_effective_proxy(
    hub_ws_url: &str,
    explicit_proxy: Option<&str>,
    no_proxy: bool,
) -> Option<String> {
    if no_proxy {
        return None;
    }
    if let Some(p) = explicit_proxy.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(p.to_string());
    }
    let target = parse_ws_target(hub_ws_url).ok()?;
    if let Some(np) = first_non_empty_env(&["NO_PROXY", "no_proxy"]) {
        if matches_no_proxy(&target.host, target.port, &np) {
            return None;
        }
    }
    if target.scheme == "wss" {
        first_non_empty_env(&[
            "PRAXLINK_PROXY",
            "HTTPS_PROXY",
            "https_proxy",
            "ALL_PROXY",
            "all_proxy",
            "HTTP_PROXY",
            "http_proxy",
        ])
    } else {
        first_non_empty_env(&[
            "PRAXLINK_PROXY",
            "HTTP_PROXY",
            "http_proxy",
            "ALL_PROXY",
            "all_proxy",
        ])
    }
}

fn format_host_port(host: &str, port: u16) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{}]:{}", host, port)
    } else {
        format!("{}:{}", host, port)
    }
}

async fn connect_via_http_proxy(proxy: &ProxyEndpoint, target: &WsTarget) -> Result<TcpStream> {
    let mut stream = TcpStream::connect((proxy.host.as_str(), proxy.port))
        .await
        .with_context(|| format!("Failed to connect to HTTP proxy {}:{}", proxy.host, proxy.port))?;
    let target_auth = format_host_port(&target.host, target.port);
    let mut req = format!(
        "CONNECT {} HTTP/1.1\r\nHost: {}\r\n",
        target_auth, target_auth
    );
    if let Some((ref user, ref pass)) = proxy.auth {
        let creds = base64::engine::general_purpose::STANDARD.encode(format!("{}:{}", user, pass));
        req.push_str(&format!("Proxy-Authorization: Basic {}\r\n", creds));
    }
    req.push_str("Proxy-Connection: Keep-Alive\r\n\r\n");

    stream
        .write_all(req.as_bytes())
        .await
        .context("Failed to send HTTP CONNECT request to proxy")?;

    let mut resp = Vec::with_capacity(256);
    let mut byte = [0u8; 1];
    while !resp.ends_with(b"\r\n\r\n") {
        if resp.len() >= MAX_HTTP_PROXY_HEADER_BYTES {
            bail!("HTTP proxy response header exceeded {} bytes", MAX_HTTP_PROXY_HEADER_BYTES);
        }
        let n = stream
            .read(&mut byte)
            .await
            .context("Failed reading HTTP proxy CONNECT response")?;
        if n == 0 {
            bail!("HTTP proxy closed connection before completing CONNECT handshake");
        }
        resp.push(byte[0]);
    }

    let header_text = String::from_utf8_lossy(&resp);
    let status_line = header_text.lines().next().unwrap_or("").trim();
    let status_code = status_line.split_whitespace().nth(1).unwrap_or("");
    if status_code != "200" {
        bail!("HTTP proxy rejected CONNECT to {}: {}", target_auth, status_line);
    }
    Ok(stream)
}

async fn connect_via_socks5_proxy(proxy: &ProxyEndpoint, target: &WsTarget) -> Result<TcpStream> {
    let mut stream = TcpStream::connect((proxy.host.as_str(), proxy.port))
        .await
        .with_context(|| format!("Failed to connect to SOCKS5 proxy {}:{}", proxy.host, proxy.port))?;

    if proxy.auth.is_some() {
        stream.write_all(&[0x05, 0x02, 0x00, 0x02]).await?;
    } else {
        stream.write_all(&[0x05, 0x01, 0x00]).await?;
    }
    let mut method_resp = [0u8; 2];
    stream
        .read_exact(&mut method_resp)
        .await
        .context("Failed reading SOCKS5 greeting reply")?;
    if method_resp[0] != 0x05 {
        bail!("Invalid SOCKS5 version byte: {}", method_resp[0]);
    }
    match method_resp[1] {
        0x00 => {}
        0x02 => {
            let (user, pass) = proxy
                .auth
                .as_ref()
                .ok_or_else(|| anyhow!("SOCKS5 proxy requires username/password"))?;
            if user.len() > 255 || pass.len() > 255 {
                bail!("SOCKS5 username/password exceeds 255 bytes");
            }
            let mut auth_req = Vec::with_capacity(3 + user.len() + pass.len());
            auth_req.push(0x01);
            auth_req.push(user.len() as u8);
            auth_req.extend_from_slice(user.as_bytes());
            auth_req.push(pass.len() as u8);
            auth_req.extend_from_slice(pass.as_bytes());
            stream.write_all(&auth_req).await?;
            let mut auth_resp = [0u8; 2];
            stream
                .read_exact(&mut auth_resp)
                .await
                .context("Failed reading SOCKS5 auth reply")?;
            if auth_resp[1] != 0x00 {
                bail!("SOCKS5 username/password authentication failed (code {})", auth_resp[1]);
            }
        }
        other => bail!("SOCKS5 proxy rejected authentication (method 0x{:02x})", other),
    }

    let mut req = Vec::with_capacity(7 + target.host.len());
    req.extend_from_slice(&[0x05, 0x01, 0x00]);
    if let Ok(v4) = target.host.parse::<Ipv4Addr>() {
        req.push(0x01);
        req.extend_from_slice(&v4.octets());
    } else if let Ok(v6) = target.host.parse::<Ipv6Addr>() {
        req.push(0x04);
        req.extend_from_slice(&v6.octets());
    } else {
        if target.host.len() > 255 {
            bail!("Target hostname exceeds 255 bytes for SOCKS5");
        }
        req.push(0x03);
        req.push(target.host.len() as u8);
        req.extend_from_slice(target.host.as_bytes());
    }
    req.extend_from_slice(&target.port.to_be_bytes());
    stream.write_all(&req).await?;

    let mut reply_hdr = [0u8; 4];
    stream
        .read_exact(&mut reply_hdr)
        .await
        .context("Failed reading SOCKS5 connect reply")?;
    if reply_hdr[0] != 0x05 {
        bail!("Invalid SOCKS5 reply version: {}", reply_hdr[0]);
    }
    if reply_hdr[1] != 0x00 {
        bail!("SOCKS5 proxy CONNECT failed with reply code 0x{:02x}", reply_hdr[1]);
    }
    match reply_hdr[3] {
        0x01 => {
            let mut tail = [0u8; 6];
            stream.read_exact(&mut tail).await?;
        }
        0x04 => {
            let mut tail = [0u8; 18];
            stream.read_exact(&mut tail).await?;
        }
        0x03 => {
            let mut len_buf = [0u8; 1];
            stream.read_exact(&mut len_buf).await?;
            let mut tail = vec![0u8; len_buf[0] as usize + 2];
            stream.read_exact(&mut tail).await?;
        }
        atyp => bail!("Unsupported SOCKS5 reply address type 0x{:02x}", atyp),
    }

    Ok(stream)
}

async fn connect_hub_ws(
    full_url: &str,
    base_url: &str,
    explicit_proxy: Option<&str>,
    no_proxy: bool,
) -> Result<(RunnerWsStream, Option<String>)> {
    let proxy_raw = resolve_effective_proxy(base_url, explicit_proxy, no_proxy);
    let fut = async {
        match proxy_raw.as_deref() {
            Some(proxy_str) => {
                let target = parse_ws_target(base_url)?;
                let proxy = parse_proxy_endpoint(proxy_str)?;
                let tcp = match proxy.kind {
                    ProxyKind::HttpConnect => connect_via_http_proxy(&proxy, &target).await?,
                    ProxyKind::Socks5 => connect_via_socks5_proxy(&proxy, &target).await?,
                };
                let (ws_stream, _) = client_async_tls(full_url, tcp)
                    .await
                    .map_err(|e| anyhow!("WebSocket handshake via proxy failed: {}", e))?;
                Ok((ws_stream, Some(redact_url_for_log(proxy_str))))
            }
            None => {
                let (ws_stream, _) = connect_async(full_url)
                    .await
                    .map_err(|e| anyhow!("Direct WebSocket connect failed: {}", e))?;
                Ok((ws_stream, None))
            }
        }
    };

    tokio::time::timeout(CONNECT_TIMEOUT, fut)
        .await
        .map_err(|_| anyhow!("Connect timed out after {}s", CONNECT_TIMEOUT.as_secs()))?
}

pub async fn run_node_loop(cfg: RunnerConfig) -> Result<()> {
    let hubs = build_hub_candidates(&cfg.hub_ws_url, &cfg.hub_fallback_urls);
    if hubs.is_empty() {
        bail!("At least one Hub WebSocket URL must be provided");
    }

    if cfg.browser_bridge_port > 0 {
        match fd_tools_browser::bridge::start_global_bridge(
            &cfg.workspace_root,
            cfg.browser_bridge_port,
        )
        .await
        {
            Ok(st) => tracing::info!(
                "Browser extension bridge listening on {} (token: {})",
                st.ws_url.as_deref().unwrap_or("loopback"),
                st.token_path.as_deref().unwrap_or(".praxlink/browser-bridge-token.txt")
            ),
            Err(e) => tracing::warn!(
                "Could not start browser extension bridge on port {}: {}",
                cfg.browser_bridge_port,
                e
            ),
        }
    }

    let jobs = JobManager::new(None);
    let mut backoff = Duration::from_secs(1);
    let mut current_idx = 0usize;
    let mut consecutive_failures = 0usize;

    loop {
        let base_hub = &hubs[current_idx];
        let full_url = build_node_ws_url(base_hub, &cfg.node_id, &cfg.token);
        let safe_hub = redact_url_for_log(base_hub);

        match connect_hub_ws(
            &full_url,
            base_hub,
            cfg.proxy_url.as_deref(),
            cfg.no_proxy,
        )
        .await
        {
            Ok((ws_stream, via_proxy)) => {
                match via_proxy {
                    Some(p) => tracing::info!(
                        "Connected to Hub '{}' as node '{}' via proxy {}",
                        safe_hub,
                        cfg.node_id,
                        p
                    ),
                    None => tracing::info!(
                        "Connected to Hub '{}' as node '{}' (direct)",
                        safe_hub,
                        cfg.node_id
                    ),
                }
                backoff = Duration::from_secs(1);
                consecutive_failures = 0;
                let (mut ws_tx, mut ws_rx) = ws_stream.split();
                let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Message>();
                let (write_dead_tx, mut write_dead_rx) = oneshot::channel::<()>();
                let node_id_hb = cfg.node_id.clone();

                let writer = tokio::spawn(async move {
                    let mut hb_interval = tokio::time::interval(Duration::from_secs(20));
                    hb_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                    loop {
                        tokio::select! {
                            maybe_msg = out_rx.recv() => {
                                match maybe_msg {
                                    Some(msg) => {
                                        if ws_tx.send(msg).await.is_err() {
                                            break;
                                        }
                                    }
                                    None => break,
                                }
                            }
                            _ = hb_interval.tick() => {
                                let ts = SystemTime::now()
                                    .duration_since(UNIX_EPOCH)
                                    .map(|d| d.as_secs() as i64)
                                    .unwrap_or(0);
                                let hb = MeshFrame::Heartbeat {
                                    node_id: node_id_hb.clone(),
                                    ts,
                                };
                                if let Ok(txt) = serde_json::to_string(&hb) {
                                    if ws_tx.send(Message::Text(txt.into())).await.is_err() {
                                        break;
                                    }
                                }
                            }
                        }
                    }
                    let _ = write_dead_tx.send(());
                });

                let mut saw_hub_keepalive = false;
                loop {
                    let next_item = tokio::select! {
                        _ = &mut write_dead_rx => break,
                        item = tokio::time::timeout(Duration::from_secs(75), ws_rx.next()) => item,
                    };
                    match next_item {
                        Ok(Some(Ok(Message::Text(text)))) => {
                            if let Ok(frame) = serde_json::from_str::<MeshFrame>(&text) {
                                match frame {
                                    MeshFrame::ToolInvoke {
                                        req_id, tool, args, ..
                                    } => {
                                        let root = cfg.workspace_root.clone();
                                        let jobs_cl = jobs.clone();
                                        let tx_cl = out_tx.clone();
                                        tokio::spawn(async move {
                                            let res = execute_local_tool(&root, &jobs_cl, &tool, &args).await;
                                            let frame = match res {
                                                Ok(v) => MeshFrame::ToolResult {
                                                    req_id,
                                                    ok: true,
                                                    content: Value::String(v),
                                                },
                                                Err(e) => MeshFrame::ToolResult {
                                                    req_id,
                                                    ok: false,
                                                    content: Value::String(e.to_string()),
                                                },
                                            };
                                            if let Ok(txt) = serde_json::to_string(&frame) {
                                                let _ = tx_cl.send(Message::Text(txt.into()));
                                            }
                                        });
                                    }
                                    MeshFrame::Heartbeat { .. } => {
                                        saw_hub_keepalive = true;
                                    }
                                    _ => {}
                                }
                            }
                        }
                        Ok(Some(Ok(Message::Ping(payload)))) => {
                            saw_hub_keepalive = true;
                            let _ = out_tx.send(Message::Pong(payload));
                        }
                        Ok(Some(Ok(Message::Pong(_)))) => {
                            saw_hub_keepalive = true;
                        }
                        Ok(Some(Ok(Message::Close(_)))) | Ok(None) | Ok(Some(Err(_))) => break,
                        Err(_) => {
                            if saw_hub_keepalive {
                                tracing::warn!("Hub heartbeat read timeout (75s), reconnecting...");
                                break;
                            }
                        }
                        _ => {}
                    }
                }
                writer.abort();
                tracing::warn!("Disconnected from Hub '{}', retrying...", safe_hub);
            }
            Err(e) => {
                consecutive_failures += 1;
                if hubs.len() > 1 {
                    let next_idx = (current_idx + 1) % hubs.len();
                    let next_safe = redact_url_for_log(&hubs[next_idx]);
                    let wait = if consecutive_failures < hubs.len() {
                        Duration::from_secs(1)
                    } else {
                        backoff
                    };
                    tracing::error!(
                        "Connect to '{}' failed: {} — failing over to '{}' in {:?}",
                        safe_hub,
                        e,
                        next_safe,
                        wait
                    );
                    current_idx = next_idx;
                    tokio::time::sleep(wait).await;
                    if consecutive_failures >= hubs.len() {
                        backoff = (backoff * 2).min(Duration::from_secs(30));
                    }
                    continue;
                } else {
                    tracing::error!(
                        "Connect to '{}' failed: {} (retry in {:?})",
                        safe_hub,
                        e,
                        backoff
                    );
                }
            }
        }

        tokio::time::sleep(backoff).await;
        backoff = (backoff * 2).min(Duration::from_secs(30));
    }
}

async fn execute_local_tool(
    root: &PathBuf,
    jobs: &JobManager,
    tool: &str,
    args: &Value,
) -> Result<String> {
    if fd_tools_desktop::is_desktop_tool(tool) {
        return fd_tools_desktop::exec_desktop_tool(tool, args).await;
    }
    if fd_tools_browser::is_browser_tool(tool) {
        return fd_tools_browser::exec_browser_tool(root, tool, args).await;
    }

    match tool {
        "fs_read" => fd_tools_dev::exec_fs_read(root, args).await,
        "fs_write" => fd_tools_dev::exec_fs_write(root, args).await,
        "fs_patch" => fd_tools_dev::exec_fs_patch(root, args).await,
        "fs_delete" => fd_tools_dev::exec_fs_delete(root, args).await,
        "fs_glob" => fd_tools_dev::exec_fs_glob(root, args).await,
        "fs_grep" => fd_tools_dev::exec_fs_grep(root, args).await,
        "git_status_diff" => fd_tools_dev::exec_git_status_diff(root, args).await,
        "shell_exec" => {
            let cmd = args["command"].as_str().unwrap_or("");
            let timeout = args
                .get("timeout_sec")
                .and_then(|v| v.as_u64())
                .unwrap_or(8)
                .min(20);
            let cwd = match args.get("cwd").and_then(|v| v.as_str()) {
                Some(sub) => resolve_safe_path(root, sub)?,
                None => root.clone(),
            };
            jobs.spawn_and_wait(cmd, &cwd, timeout)
                .await
                .map(|v| v.to_string())
        }
        "job_poll" => {
            let jid = args["job_id"].as_str().unwrap_or("");
            let after = args.get("after_seq").and_then(|v| v.as_u64()).unwrap_or(0);
            jobs.poll(jid, after).await.map(|v| v.to_string())
        }
        "job_kill" => {
            let jid = args["job_id"].as_str().unwrap_or("");
            jobs.kill(jid).await.map(|v| v.to_string())
        }
        "ops_sys_info" => fd_tools_ops::exec_ops_sys_info(args).await,
        "ops_docker_ps" => fd_tools_ops::exec_ops_docker_ps(args).await,
        "ops_docker_logs" => fd_tools_ops::exec_ops_docker_logs(args).await,
        "ops_docker_action" => fd_tools_ops::exec_ops_docker_action(args).await,
        "pc_screenshot" => fd_tools_ops::exec_pc_screenshot(root, args).await,
        "pc_clipboard" => fd_tools_ops::exec_pc_clipboard(args).await,
        "pc_open" => fd_tools_ops::exec_pc_open(args).await,
        "pc_notify" => fd_tools_ops::exec_pc_notify(args).await,
        "pc_window_list" => fd_tools_ops::exec_pc_window_list().await,
        "pc_process_kill" => fd_tools_ops::exec_pc_process_kill(args).await,
        _ => anyhow::bail!("Unsupported tool on node: {}", tool),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    #[test]
    fn test_parse_ws_target() {
        let t1 = parse_ws_target("wss://hub.example.com/ws/node").unwrap();
        assert_eq!(t1.scheme, "wss");
        assert_eq!(t1.host, "hub.example.com");
        assert_eq!(t1.port, 443);

        let t2 = parse_ws_target("ws://127.0.0.1:8765/ws/node?foo=1").unwrap();
        assert_eq!(t2.scheme, "ws");
        assert_eq!(t2.host, "127.0.0.1");
        assert_eq!(t2.port, 8765);

        let t3 = parse_ws_target("wss://[::1]:9443/ws/node").unwrap();
        assert_eq!(t3.host, "::1");
        assert_eq!(t3.port, 9443);

        assert!(parse_ws_target("https://hub.example.com").is_err());
    }

    #[test]
    fn test_parse_proxy_endpoint() {
        let p1 = parse_proxy_endpoint("http://user:s3cr3t@127.0.0.1:7897").unwrap();
        assert_eq!(p1.kind, ProxyKind::HttpConnect);
        assert_eq!(p1.host, "127.0.0.1");
        assert_eq!(p1.port, 7897);
        assert_eq!(p1.auth, Some(("user".to_string(), "s3cr3t".to_string())));

        let p2 = parse_proxy_endpoint("127.0.0.1:7897").unwrap();
        assert_eq!(p2.kind, ProxyKind::HttpConnect);
        assert_eq!(p2.host, "127.0.0.1");
        assert_eq!(p2.port, 7897);
        assert_eq!(p2.auth, None);

        let p3 = parse_proxy_endpoint("socks5h://127.0.0.1:1080").unwrap();
        assert_eq!(p3.kind, ProxyKind::Socks5);
        assert_eq!(p3.port, 1080);

        assert!(parse_proxy_endpoint("https://proxy.example.com:8443").is_err());
    }

    #[test]
    fn test_matches_no_proxy() {
        assert!(matches_no_proxy("localhost", 8765, "127.0.0.1,localhost"));
        assert!(matches_no_proxy("api.internal.local", 443, ".internal.local"));
        assert!(matches_no_proxy("internal.local", 443, ".internal.local"));
        assert!(!matches_no_proxy("other.local", 443, ".internal.local"));
        assert!(matches_no_proxy("hub.example.com", 8765, "hub.example.com:8765"));
        assert!(!matches_no_proxy("hub.example.com", 443, "hub.example.com:8765"));
        assert!(matches_no_proxy("anything.example.com", 443, "*"));
    }

    #[test]
    fn test_build_hub_candidates_and_redaction() {
        let hubs = build_hub_candidates(
            "wss://primary.example.com/ws/node",
            &[
                "  ".to_string(),
                "wss://primary.example.com/ws/node".to_string(),
                "wss://backup.example.com/ws/node".to_string(),
            ],
        );
        assert_eq!(
            hubs,
            vec![
                "wss://primary.example.com/ws/node",
                "wss://backup.example.com/ws/node"
            ]
        );

        assert_eq!(
            redact_url_for_log("http://alice:hunter2@127.0.0.1:7897"),
            "http://***@127.0.0.1:7897"
        );
        assert_eq!(
            redact_url_for_log("wss://hub.example.com/ws/node?node_id=pc1&token=supersecret"),
            "wss://hub.example.com/ws/node?node_id=pc1&token=***"
        );
    }

    #[tokio::test]
    async fn test_http_connect_proxy_handshake() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 512];
            let n = sock.read(&mut buf).await.unwrap();
            let req = String::from_utf8_lossy(&buf[..n]);
            assert!(req.starts_with("CONNECT hub.example.com:443 HTTP/1.1\r\n"));
            assert!(req.contains("Proxy-Authorization: Basic dXNlcjpwYXNz\r\n"));
            sock.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\nPING")
                .await
                .unwrap();
        });

        let proxy = ProxyEndpoint {
            kind: ProxyKind::HttpConnect,
            host: "127.0.0.1".to_string(),
            port: addr.port(),
            auth: Some(("user".to_string(), "pass".to_string())),
        };
        let target = WsTarget {
            scheme: "wss".to_string(),
            host: "hub.example.com".to_string(),
            port: 443,
        };
        let mut tunnel = connect_via_http_proxy(&proxy, &target).await.unwrap();
        let mut payload = [0u8; 4];
        tunnel.read_exact(&mut payload).await.unwrap();
        assert_eq!(&payload, b"PING");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn test_socks5_proxy_handshake() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut greet = [0u8; 3];
            sock.read_exact(&mut greet).await.unwrap();
            assert_eq!(greet, [0x05, 0x01, 0x00]);
            sock.write_all(&[0x05, 0x00]).await.unwrap();

            let mut hdr = [0u8; 4];
            sock.read_exact(&mut hdr).await.unwrap();
            assert_eq!(hdr, [0x05, 0x01, 0x00, 0x03]);
            let mut len = [0u8; 1];
            sock.read_exact(&mut len).await.unwrap();
            let mut rest = vec![0u8; len[0] as usize + 2];
            sock.read_exact(&mut rest).await.unwrap();
            assert_eq!(&rest[..len[0] as usize], b"hub.example.com");
            assert_eq!(&rest[len[0] as usize..], &443u16.to_be_bytes());

            sock.write_all(&[0x05, 0x00, 0x00, 0x01, 127, 0, 0, 1, 0x1F, 0x90])
                .await
                .unwrap();
            sock.write_all(b"OK").await.unwrap();
        });

        let proxy = ProxyEndpoint {
            kind: ProxyKind::Socks5,
            host: "127.0.0.1".to_string(),
            port: addr.port(),
            auth: None,
        };
        let target = WsTarget {
            scheme: "wss".to_string(),
            host: "hub.example.com".to_string(),
            port: 443,
        };
        let mut tunnel = connect_via_socks5_proxy(&proxy, &target).await.unwrap();
        let mut payload = [0u8; 2];
        tunnel.read_exact(&mut payload).await.unwrap();
        assert_eq!(&payload, b"OK");
        server.await.unwrap();
    }
}
