use crate::bridge::{global_bridge, ExtensionBridge};
use crate::profile::{
    cdp_launch_hint, default_attach_hint, discover_default_browser_cdp, find_browser_binary,
    BrowserKind, ProfileMode, ResolvedProfile, DISK_CACHE_SIZE_BYTES, MEDIA_CACHE_SIZE_BYTES,
};
use anyhow::{anyhow, bail, Context, Result};
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::future::Future;
use std::pin::Pin;
use std::process::Stdio;
use std::time::Duration;
use tokio::net::TcpStream;
use tokio_tungstenite::{connect_async, tungstenite::Message, MaybeTlsStream, WebSocketStream};

const LOOPBACK_HOST: &str = "127.0.0.1";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CdpTarget {
    pub id: String,
    pub title: String,
    pub url: String,
    #[serde(rename = "type")]
    pub target_type: String,
    #[serde(rename = "webSocketDebuggerUrl")]
    pub ws_url: Option<String>,
}

#[derive(Debug, Clone)]
pub enum CdpEndpoint {
    /// Standard HTTP + per-target WebSocket CDP port (e.g. `--remote-debugging-port=9222`).
    HttpPort(u16),
    /// Browser-level WebSocket endpoint (e.g. `DevToolsActivePort` from `edge://inspect/#remote-debugging`).
    BrowserWs { port: u16, ws_url: String },
    /// Reverse-connected MV3 Chrome/Edge extension using `chrome.debugger` over loopback WebSocket.
    ExtensionBridge {
        profile_id: String,
        profile_alias: String,
        bridge_port: u16,
    },
}

impl CdpEndpoint {
    pub fn port(&self) -> u16 {
        match self {
            Self::HttpPort(p) => *p,
            Self::BrowserWs { port, .. } => *port,
            Self::ExtensionBridge { bridge_port, .. } => *bridge_port,
        }
    }

    pub fn transport_kind(&self) -> &'static str {
        match self {
            Self::HttpPort(_) => "http_cdp",
            Self::BrowserWs { .. } => "devtools_active_port_ws",
            Self::ExtensionBridge { .. } => "extension_bridge",
        }
    }
}

pub type CdpBoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Abstract transport for dispatching standard CDP JSON-RPC commands to a target tab.
pub trait CdpTransport: Send {
    fn call<'a>(&'a mut self, method: &'a str, params: Value) -> CdpBoxFuture<'a, Result<Value>>;
}

struct DirectWsTransport {
    ws: WebSocketStream<MaybeTlsStream<TcpStream>>,
    next_id: u64,
    session_id: Option<String>,
}

impl CdpTransport for DirectWsTransport {
    fn call<'a>(&'a mut self, method: &'a str, params: Value) -> CdpBoxFuture<'a, Result<Value>> {
        Box::pin(async move {
            let id = self.next_id;
            self.next_id += 1;
            send_cdp_raw(
                &mut self.ws,
                id,
                self.session_id.as_deref(),
                method,
                params,
                15,
            )
            .await
        })
    }
}

struct ExtensionBridgeTransport {
    bridge: ExtensionBridge,
    profile_id: String,
    tab_id: String,
}

impl CdpTransport for ExtensionBridgeTransport {
    fn call<'a>(&'a mut self, method: &'a str, params: Value) -> CdpBoxFuture<'a, Result<Value>> {
        Box::pin(async move {
            self.bridge
                .send_cdp(&self.profile_id, &self.tab_id, method, params)
                .await
        })
    }
}

pub struct CdpSession {
    transport: Box<dyn CdpTransport>,
    pub target: CdpTarget,
}

async fn connect_ws(ws_url: &str) -> Result<WebSocketStream<MaybeTlsStream<TcpStream>>> {
    let ws_res = tokio::time::timeout(Duration::from_secs(5), connect_async(ws_url)).await;
    match ws_res {
        Ok(Ok((ws, _))) => Ok(ws),
        Ok(Err(e)) => {
            let detail = e.to_string();
            let hint = if detail.contains("403") || detail.to_lowercase().contains("forbidden") {
                "Browser rejected WebSocket Origin (HTTP 403). Restart the debug browser with `--remote-allow-origins=*` and an isolated `--user-data-dir`."
            } else if detail.to_lowercase().contains("refused") {
                "WebSocket connection was refused; the tab or browser process may have closed."
            } else {
                "Verify the endpoint is owned by a Chromium/Edge CDP instance."
            };
            bail!(
                "CDP_WS_HANDSHAKE_FAILED: could not open WebSocket '{}' — {} | Hint: {}",
                ws_url,
                detail,
                hint
            );
        }
        Err(_) => bail!(
            "CDP_WS_HANDSHAKE_FAILED: WebSocket handshake to '{}' timed out after 5s.",
            ws_url
        ),
    }
}

async fn send_cdp_raw(
    ws: &mut WebSocketStream<MaybeTlsStream<TcpStream>>,
    req_id: u64,
    session_id: Option<&str>,
    method: &str,
    params: Value,
    timeout_secs: u64,
) -> Result<Value> {
    let mut payload = json!({
        "id": req_id,
        "method": method,
        "params": params,
    });
    if let Some(sid) = session_id {
        payload["sessionId"] = Value::String(sid.to_string());
    }
    ws.send(Message::Text(payload.to_string().into())).await?;

    let recv = tokio::time::timeout(Duration::from_secs(timeout_secs), async {
        while let Some(frame) = ws.next().await {
            match frame {
                Ok(Message::Text(text)) => {
                    if let Ok(v) = serde_json::from_str::<Value>(&text) {
                        if v.get("id").and_then(|x| x.as_u64()) == Some(req_id) {
                            if let Some(err) = v.get("error") {
                                return Err(anyhow!("CDP error ({}): {}", method, err));
                            }
                            return Ok(v.get("result").cloned().unwrap_or(Value::Null));
                        }
                    }
                }
                Ok(Message::Ping(p)) => {
                    let _ = ws.send(Message::Pong(p)).await;
                }
                Ok(Message::Close(_)) => {
                    return Err(anyhow!(
                        "CDP WebSocket closed before response to '{}'",
                        method
                    ));
                }
                Err(e) => {
                    return Err(anyhow!("CDP WebSocket error during '{}': {}", method, e));
                }
                _ => {}
            }
        }
        Err(anyhow!(
            "CDP WebSocket stream ended before response to '{}'",
            method
        ))
    })
    .await;

    match recv {
        Ok(res) => res,
        Err(_) => bail!("CDP_TIMEOUT: '{}' timed out after {}s", method, timeout_secs),
    }
}

async fn require_global_bridge() -> Result<ExtensionBridge> {
    global_bridge().await.ok_or_else(|| {
        anyhow!(
            "EXTENSION_BRIDGE_DISABLED: Browser extension bridge is not running on this node (check --browser-bridge-port)."
        )
    })
}

impl CdpSession {
    pub fn with_transport(transport: Box<dyn CdpTransport>, target: CdpTarget) -> Self {
        Self { transport, target }
    }

    pub async fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        self.transport.call(method, params).await
    }

    pub async fn attach_tab(endpoint: &CdpEndpoint, tab_id: Option<&str>) -> Result<Self> {
        match endpoint {
            CdpEndpoint::HttpPort(port) => {
                let tabs = list_tabs_http(*port).await?;
                let target = select_target(&tabs, tab_id).with_context(|| {
                    format!(
                        "Browser is listening on port {}, but no matching debuggable 'page' tab was found.",
                        port
                    )
                })?;
                let ws_url = target.ws_url.as_deref().with_context(|| {
                    format!(
                        "Target tab '{}' does not expose webSocketDebuggerUrl",
                        target.id
                    )
                })?;
                let ws = connect_ws(ws_url).await?;
                Ok(Self {
                    transport: Box::new(DirectWsTransport {
                        ws,
                        next_id: 1,
                        session_id: None,
                    }),
                    target,
                })
            }
            CdpEndpoint::BrowserWs { ws_url, .. } => {
                let mut ws = connect_ws(ws_url).await?;
                let targets_val =
                    send_cdp_raw(&mut ws, 1, None, "Target.getTargets", json!({}), 10).await?;
                let tabs = parse_target_infos(&targets_val);
                let target = select_target(&tabs, tab_id).ok_or_else(|| {
                    anyhow!(
                        "Default browser CDP is connected, but no matching 'page' tab was found."
                    )
                })?;
                let attach_res = send_cdp_raw(
                    &mut ws,
                    2,
                    None,
                    "Target.attachToTarget",
                    json!({ "targetId": target.id, "flatten": true }),
                    10,
                )
                .await?;
                let sid = attach_res
                    .get("sessionId")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
                    .ok_or_else(|| anyhow!("Target.attachToTarget returned no sessionId"))?;
                Ok(Self {
                    transport: Box::new(DirectWsTransport {
                        ws,
                        next_id: 3,
                        session_id: Some(sid),
                    }),
                    target,
                })
            }
            CdpEndpoint::ExtensionBridge { profile_id, .. } => {
                let bridge = require_global_bridge().await?;
                let tabs = bridge.list_tabs(profile_id).await?;
                let target = select_target(&tabs, tab_id).ok_or_else(|| {
                    anyhow!(
                        "Browser extension profile '{}' is connected, but no matching debuggable tab was found.",
                        profile_id
                    )
                })?;
                Ok(Self {
                    transport: Box::new(ExtensionBridgeTransport {
                        bridge,
                        profile_id: profile_id.clone(),
                        tab_id: target.id.clone(),
                    }),
                    target,
                })
            }
        }
    }
}

fn cdp_http_url(debug_port: u16, path: &str) -> String {
    format!("http://{}:{}{}", LOOPBACK_HOST, debug_port, path)
}

fn parse_target_infos(val: &Value) -> Vec<CdpTarget> {
    val.get("targetInfos")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    let target_type = item.get("type")?.as_str()?.to_string();
                    if target_type != "page" {
                        return None;
                    }
                    Some(CdpTarget {
                        id: item.get("targetId")?.as_str()?.to_string(),
                        title: item
                            .get("title")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string(),
                        url: item
                            .get("url")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string(),
                        target_type,
                        ws_url: None,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn select_target(tabs: &[CdpTarget], tab_id: Option<&str>) -> Option<CdpTarget> {
    if let Some(tid) = tab_id.map(str::trim).filter(|s| !s.is_empty()) {
        return tabs
            .iter()
            .find(|t| t.id == tid || t.id.starts_with(tid))
            .cloned();
    }
    tabs.iter()
        .find(|t| {
            !t.url.starts_with("devtools://")
                && !t.url.starts_with("chrome-extension://")
                && !t.url.starts_with("extension://")
        })
        .or_else(|| tabs.first())
        .cloned()
}

pub async fn list_tabs_http(debug_port: u16) -> Result<Vec<CdpTarget>> {
    let url = cdp_http_url(debug_port, "/json/list");
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(3))
        .build()?;
    let resp = client.get(&url).send().await.map_err(|e| {
        if e.is_connect() {
            anyhow!(
                "CDP_PORT_CLOSED: port {} is not listening ({})",
                debug_port,
                e
            )
        } else {
            anyhow!("CDP_HTTP_ERROR: failed querying {} ({})", url, e)
        }
    })?;

    let status = resp.status();
    if !status.is_success() {
        bail!("CDP_HTTP_ERROR: {} returned HTTP {}", url, status);
    }

    let targets: Vec<CdpTarget> = resp
        .json()
        .await
        .with_context(|| format!("CDP_PROTOCOL_ERROR: invalid JSON from {}", url))?;
    Ok(targets
        .into_iter()
        .filter(|t| t.target_type == "page")
        .collect())
}

pub async fn list_targets(endpoint: &CdpEndpoint) -> Result<Vec<CdpTarget>> {
    match endpoint {
        CdpEndpoint::HttpPort(port) => list_tabs_http(*port).await,
        CdpEndpoint::BrowserWs { ws_url, .. } => {
            let mut ws = connect_ws(ws_url).await?;
            let res = send_cdp_raw(&mut ws, 1, None, "Target.getTargets", json!({}), 10).await?;
            Ok(parse_target_infos(&res))
        }
        CdpEndpoint::ExtensionBridge { profile_id, .. } => {
            let bridge = require_global_bridge().await?;
            bridge.list_tabs(profile_id).await
        }
    }
}

pub async fn create_tab(endpoint: &CdpEndpoint, url: &str) -> Result<CdpTarget> {
    let target_url = if url.trim().is_empty() {
        "about:blank"
    } else {
        url.trim()
    };
    match endpoint {
        CdpEndpoint::HttpPort(port) => {
            let client = reqwest::Client::builder()
                .timeout(Duration::from_secs(5))
                .build()?;
            let encoded = percent_encode_query_url(target_url);
            let new_url = cdp_http_url(*port, &format!("/json/new?{}", encoded));
            let resp = match client.put(&new_url).send().await {
                Ok(r) if r.status().is_success() => r,
                _ => client
                    .get(&new_url)
                    .send()
                    .await
                    .with_context(|| format!("Failed creating new tab on port {}", port))?,
            };
            if !resp.status().is_success() {
                bail!("CDP /json/new failed with HTTP {}", resp.status());
            }
            let target: CdpTarget = resp.json().await.context("Invalid JSON from /json/new")?;
            Ok(target)
        }
        CdpEndpoint::BrowserWs { ws_url, .. } => {
            let mut ws = connect_ws(ws_url).await?;
            let res = send_cdp_raw(
                &mut ws,
                1,
                None,
                "Target.createTarget",
                json!({ "url": target_url }),
                10,
            )
            .await?;
            let tid = res
                .get("targetId")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            Ok(CdpTarget {
                id: tid,
                title: String::new(),
                url: target_url.to_string(),
                target_type: "page".to_string(),
                ws_url: None,
            })
        }
        CdpEndpoint::ExtensionBridge { profile_id, .. } => {
            let bridge = require_global_bridge().await?;
            bridge.create_tab(profile_id, target_url).await
        }
    }
}

pub async fn close_tab(endpoint: &CdpEndpoint, tab_id: &str) -> Result<bool> {
    match endpoint {
        CdpEndpoint::HttpPort(port) => {
            let client = reqwest::Client::builder()
                .timeout(Duration::from_secs(5))
                .build()?;
            let url = cdp_http_url(*port, &format!("/json/close/{}", tab_id));
            let resp = client.get(&url).send().await?;
            Ok(resp.status().is_success())
        }
        CdpEndpoint::BrowserWs { ws_url, .. } => {
            let mut ws = connect_ws(ws_url).await?;
            let res = send_cdp_raw(
                &mut ws,
                1,
                None,
                "Target.closeTarget",
                json!({ "targetId": tab_id }),
                10,
            )
            .await?;
            Ok(res.get("success").and_then(|v| v.as_bool()).unwrap_or(true))
        }
        CdpEndpoint::ExtensionBridge { profile_id, .. } => {
            let bridge = require_global_bridge().await?;
            bridge.close_tab(profile_id, tab_id).await
        }
    }
}

pub async fn activate_tab(endpoint: &CdpEndpoint, tab_id: &str) -> Result<bool> {
    match endpoint {
        CdpEndpoint::HttpPort(port) => {
            let client = reqwest::Client::builder()
                .timeout(Duration::from_secs(5))
                .build()?;
            let url = cdp_http_url(*port, &format!("/json/activate/{}", tab_id));
            let resp = client.get(&url).send().await?;
            Ok(resp.status().is_success())
        }
        CdpEndpoint::BrowserWs { ws_url, .. } => {
            let mut ws = connect_ws(ws_url).await?;
            send_cdp_raw(
                &mut ws,
                1,
                None,
                "Target.activateTarget",
                json!({ "targetId": tab_id }),
                10,
            )
            .await?;
            Ok(true)
        }
        CdpEndpoint::ExtensionBridge { profile_id, .. } => {
            let bridge = require_global_bridge().await?;
            bridge.activate_tab(profile_id, tab_id).await
        }
    }
}

fn percent_encode_query_url(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for b in input.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b':' | b'/' => {
                out.push(b as char);
            }
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}

pub async fn launch_browser_for_cdp(
    prof: &ResolvedProfile,
    initial_url: Option<&str>,
) -> Result<BrowserKind> {
    let profile_dir = prof
        .profile_dir
        .as_deref()
        .ok_or_else(|| anyhow!("Cannot launch browser without a resolved profile directory"))?;

    let (kind, bin) = find_browser_binary(prof.browser).ok_or_else(|| {
        anyhow!(
            "auto_launch failed: could not locate Chrome or Edge binary. {}",
            cdp_launch_hint(prof.debug_port, profile_dir)
        )
    })?;

    std::fs::create_dir_all(profile_dir).with_context(|| {
        format!(
            "Failed to create browser profile dir: {}",
            profile_dir.display()
        )
    })?;

    let mut args = vec![
        format!("--remote-debugging-port={}", prof.debug_port),
        "--remote-allow-origins=*".to_string(),
        format!("--user-data-dir={}", profile_dir.display()),
        format!("--disk-cache-size={}", DISK_CACHE_SIZE_BYTES),
        format!("--media-cache-size={}", MEDIA_CACHE_SIZE_BYTES),
        "--disable-background-timer-throttling".to_string(),
        "--disable-backgrounding-occluded-windows".to_string(),
        "--disable-renderer-backgrounding".to_string(),
        "--disable-features=CalculateNativeWinOcclusion".to_string(),
        "--no-first-run".to_string(),
        "--no-default-browser-check".to_string(),
    ];

    if prof.headless {
        args.push("--headless=new".to_string());
        args.push("--window-size=1280,800".to_string());
    } else {
        args.push("--new-window".to_string());
    }

    args.push(
        initial_url
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("about:blank")
            .to_string(),
    );

    let mut cmd = std::process::Command::new(&bin);
    cmd.args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    cmd.spawn()
        .with_context(|| format!("Failed to launch browser at {}", bin.display()))?;

    for _ in 0..32 {
        tokio::time::sleep(Duration::from_millis(250)).await;
        if list_tabs_http(prof.debug_port).await.is_ok() {
            return Ok(kind);
        }
    }

    bail!(
        "Launched '{}' on port {}, but CDP endpoint did not become ready within 8s (profile: {}). \
         If an existing browser instance intercepted the launch, try a different `debug_port` (e.g. 9224).",
        bin.display(),
        prof.debug_port,
        profile_dir.display()
    )
}

pub async fn resolve_cdp_endpoint(
    prof: &ResolvedProfile,
    allow_auto_launch: bool,
    initial_url: Option<&str>,
) -> Result<(CdpEndpoint, bool)> {
    match prof.mode {
        ProfileMode::Default => {
            if prof.explicit_port && list_tabs_http(prof.debug_port).await.is_ok() {
                return Ok((CdpEndpoint::HttpPort(prof.debug_port), false));
            }
            if let Some((_kind, _dir, active)) = discover_default_browser_cdp(prof.browser) {
                if list_tabs_http(active.port).await.is_ok() {
                    return Ok((CdpEndpoint::HttpPort(active.port), false));
                }
                let ws_url = active.ws_url();
                if connect_ws(&ws_url).await.is_ok() {
                    return Ok((
                        CdpEndpoint::BrowserWs {
                            port: active.port,
                            ws_url,
                        },
                        false,
                    ));
                }
            }
            if !prof.explicit_port && list_tabs_http(prof.debug_port).await.is_ok() {
                return Ok((CdpEndpoint::HttpPort(prof.debug_port), false));
            }
            bail!("{}", default_attach_hint(prof.browser));
        }
        ProfileMode::Isolated | ProfileMode::Ephemeral | ProfileMode::Custom => {
            let profile_dir = prof
                .profile_dir
                .as_deref()
                .ok_or_else(|| anyhow!("Missing profile_dir for {:?}", prof.mode))?;

            match list_tabs_http(prof.debug_port).await {
                Ok(_) => Ok((CdpEndpoint::HttpPort(prof.debug_port), false)),
                Err(e) if e.to_string().starts_with("CDP_PORT_CLOSED") => {
                    if allow_auto_launch || prof.auto_launch {
                        launch_browser_for_cdp(prof, initial_url).await?;
                        Ok((CdpEndpoint::HttpPort(prof.debug_port), true))
                    } else {
                        bail!("{}", cdp_launch_hint(prof.debug_port, profile_dir));
                    }
                }
                Err(e) => Err(e),
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedKeyCombo {
    pub modifiers: u32,
    pub key: String,
    pub code: String,
    pub windows_vk: u32,
    pub text: Option<String>,
}

/// Parse a human-friendly key or shortcut combo like `"Enter"`, `"Ctrl+A"`, `"Ctrl+Shift+Z"`, `"ArrowDown"`.
pub fn parse_key_combo(combo: &str) -> Result<ParsedKeyCombo> {
    let trimmed = combo.trim();
    if trimmed.is_empty() {
        bail!("Key combo cannot be empty");
    }

    let parts: Vec<&str> = trimmed
        .split('+')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if parts.is_empty() {
        bail!("Invalid key combo '{}'", combo);
    }

    let mut modifiers: u32 = 0;
    let main_raw = if parts.len() == 1 {
        parts[0]
    } else {
        for &m in &parts[..parts.len() - 1] {
            match m.to_ascii_lowercase().as_str() {
                "alt" | "option" => modifiers |= 1,
                "ctrl" | "control" => modifiers |= 2,
                "meta" | "cmd" | "command" | "win" | "super" => modifiers |= 4,
                "shift" => modifiers |= 8,
                other => bail!("Unknown modifier '{}' in combo '{}'", other, combo),
            }
        }
        parts[parts.len() - 1]
    };

    let (key, code, vk, text) = match main_raw.to_ascii_lowercase().as_str() {
        "enter" | "return" => ("Enter".into(), "Enter".into(), 13, Some("\r".into())),
        "tab" => ("Tab".into(), "Tab".into(), 9, None),
        "escape" | "esc" => ("Escape".into(), "Escape".into(), 27, None),
        "backspace" => ("Backspace".into(), "Backspace".into(), 8, None),
        "delete" | "del" => ("Delete".into(), "Delete".into(), 46, None),
        "space" => (" ".into(), "Space".into(), 32, Some(" ".into())),
        "arrowup" | "up" => ("ArrowUp".into(), "ArrowUp".into(), 38, None),
        "arrowdown" | "down" => ("ArrowDown".into(), "ArrowDown".into(), 40, None),
        "arrowleft" | "left" => ("ArrowLeft".into(), "ArrowLeft".into(), 37, None),
        "arrowright" | "right" => ("ArrowRight".into(), "ArrowRight".into(), 39, None),
        "home" => ("Home".into(), "Home".into(), 36, None),
        "end" => ("End".into(), "End".into(), 35, None),
        "pageup" | "pgup" => ("PageUp".into(), "PageUp".into(), 33, None),
        "pagedown" | "pgdn" => ("PageDown".into(), "PageDown".into(), 34, None),
        "insert" => ("Insert".into(), "Insert".into(), 45, None),
        s if s.starts_with('f') && s.len() <= 3 => {
            if let Ok(n) = s[1..].parse::<u32>() {
                if (1..=12).contains(&n) {
                    let fk = format!("F{}", n);
                    (fk.clone(), fk, 111 + n, None)
                } else {
                    bail!(
                        "Unsupported function key '{}' in combo '{}'",
                        main_raw,
                        combo
                    );
                }
            } else {
                single_char_key(main_raw, modifiers)?
            }
        }
        _ => single_char_key(main_raw, modifiers)?,
    };

    Ok(ParsedKeyCombo {
        modifiers,
        key,
        code,
        windows_vk: vk,
        text,
    })
}

fn single_char_key(raw: &str, modifiers: u32) -> Result<(String, String, u32, Option<String>)> {
    let mut chars = raw.chars();
    let Some(ch) = chars.next() else {
        bail!("Empty key token");
    };
    if chars.next().is_some() {
        bail!("Unsupported key name '{}'", raw);
    }

    if ch.is_ascii_alphabetic() {
        let upper = ch.to_ascii_uppercase();
        let lower = ch.to_ascii_lowercase();
        let vk = upper as u32;
        let code = format!("Key{}", upper);
        let key_str = if (modifiers & 8) != 0 {
            upper.to_string()
        } else {
            lower.to_string()
        };
        let text = if (modifiers & (1 | 2 | 4)) == 0 {
            Some(key_str.clone())
        } else {
            None
        };
        return Ok((key_str, code, vk, text));
    }
    if ch.is_ascii_digit() {
        let vk = ch as u32;
        let code = format!("Digit{}", ch);
        let key_str = ch.to_string();
        let text = if (modifiers & (1 | 2 | 4)) == 0 {
            Some(key_str.clone())
        } else {
            None
        };
        return Ok((key_str, code, vk, text));
    }
    let key_str = ch.to_string();
    let text = if (modifiers & (1 | 2 | 4)) == 0 {
        Some(key_str.clone())
    } else {
        None
    };
    Ok((key_str, String::new(), 0, text))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_key_combo_handles_special_and_shortcuts() {
        let enter = parse_key_combo("Enter").unwrap();
        assert_eq!(enter.modifiers, 0);
        assert_eq!(enter.key, "Enter");
        assert_eq!(enter.windows_vk, 13);
        assert_eq!(enter.text.as_deref(), Some("\r"));

        let ctrl_a = parse_key_combo("Ctrl+A").unwrap();
        assert_eq!(ctrl_a.modifiers, 2);
        assert_eq!(ctrl_a.key, "a");
        assert_eq!(ctrl_a.code, "KeyA");
        assert_eq!(ctrl_a.windows_vk, 65);
        assert_eq!(ctrl_a.text, None);

        let combo = parse_key_combo("Ctrl+Shift+Z").unwrap();
        assert_eq!(combo.modifiers, 10);
        assert_eq!(combo.key, "Z");
        assert_eq!(combo.code, "KeyZ");

        let f5 = parse_key_combo("F5").unwrap();
        assert_eq!(f5.key, "F5");
        assert_eq!(f5.windows_vk, 116);

        assert!(parse_key_combo("BogusMod+A").is_err());
        assert!(parse_key_combo("").is_err());
    }
}


#[cfg(test)]
mod transport_tests {
    use super::*;

    struct MockTransport {
        seen: Vec<(String, Value)>,
    }

    impl CdpTransport for MockTransport {
        fn call<'a>(&'a mut self, method: &'a str, params: Value) -> CdpBoxFuture<'a, Result<Value>> {
            Box::pin(async move {
                self.seen.push((method.to_string(), params.clone()));
                Ok(json!({ "echo_method": method, "echo_params": params }))
            })
        }
    }

    #[tokio::test]
    async fn cdp_session_dispatches_through_abstract_transport() {
        let target = CdpTarget {
            id: "tab-42".to_string(),
            title: "Mock".to_string(),
            url: "https://example.test".to_string(),
            target_type: "page".to_string(),
            ws_url: None,
        };
        let mut session = CdpSession::with_transport(
            Box::new(MockTransport { seen: Vec::new() }),
            target,
        );
        let res = session
            .call("Page.navigate", json!({ "url": "https://rust-lang.org" }))
            .await
            .unwrap();
        assert_eq!(res["echo_method"], "Page.navigate");
        assert_eq!(res["echo_params"]["url"], "https://rust-lang.org");
    }
}
