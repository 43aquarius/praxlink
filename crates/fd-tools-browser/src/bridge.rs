use crate::cdp::CdpTarget;
use anyhow::{anyhow, bail, Context, Result};
use fd_core::constant_time_eq;
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, OnceLock,
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::{mpsc, oneshot, Mutex, RwLock},
};
use tokio_tungstenite::{
    accept_hdr_async,
    tungstenite::{
        handshake::server::{ErrorResponse, Request, Response},
        http::StatusCode,
        Message,
    },
};
use uuid::Uuid;

pub const DEFAULT_BRIDGE_PORT: u16 = 9334;
pub const BRIDGE_TOKEN_REL_PATH: &str = ".praxlink/browser-bridge-token.txt";
const DEFAULT_REQUEST_TIMEOUT_SECS: u64 = 15;

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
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

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = &input[i + 1..i + 3];
            if let Ok(v) = u8::from_str_radix(hex, 16) {
                out.push(v);
                i += 3;
                continue;
            }
        } else if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn extract_handshake_token(req: &Request) -> Option<String> {
    if let Some(auth) = req.headers().get("authorization").and_then(|v| v.to_str().ok()) {
        if let Some((scheme, tok)) = auth.split_once(char::is_whitespace) {
            if scheme.eq_ignore_ascii_case("bearer") {
                let t = tok.trim();
                if !t.is_empty() {
                    return Some(t.to_string());
                }
            }
        }
    }

    if let Some(query) = req.uri().query() {
        for pair in query.split('&') {
            if let Some((k, v)) = pair.split_once('=') {
                if k == "token" {
                    let decoded = percent_decode(v);
                    let trimmed = decoded.trim();
                    if !trimmed.is_empty() {
                        return Some(trimmed.to_string());
                    }
                }
            }
        }
    }
    None
}

/// Load or generate a persistent 256-bit (64 hex chars) high-entropy bridge token under `<workspace>/.praxlink/`.
pub fn load_or_create_bridge_token(workspace_root: &Path) -> Result<(PathBuf, String)> {
    let token_path = workspace_root.join(BRIDGE_TOKEN_REL_PATH);
    if let Ok(existing) = std::fs::read_to_string(&token_path) {
        let trimmed = existing.trim();
        if trimmed.len() >= 32 {
            return Ok((token_path, trimmed.to_string()));
        }
    }

    if let Some(parent) = token_path.parent() {
        std::fs::create_dir_all(parent).with_context(|| {
            format!(
                "Failed to create browser bridge config directory: {}",
                parent.display()
            )
        })?;
    }

    let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    std::fs::write(&token_path, format!("{}\n", token)).with_context(|| {
        format!(
            "Failed to persist browser bridge token: {}",
            token_path.display()
        )
    })?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&token_path, std::fs::Permissions::from_mode(0o600));
    }

    Ok((token_path, token))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtensionProfileInfo {
    pub profile_id: String,
    pub profile_alias: String,
    pub browser: String,
    pub extension_version: String,
    pub tabs_count: usize,
    pub connected_at_ms: u64,
    pub last_seen_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BridgeStatus {
    pub running: bool,
    pub port: Option<u16>,
    pub ws_url: Option<String>,
    pub token_path: Option<String>,
    pub connected_profiles: Vec<ExtensionProfileInfo>,
}

struct ConnectedProfile {
    profile_id: String,
    profile_alias: RwLock<String>,
    browser: RwLock<String>,
    extension_version: RwLock<String>,
    tabs: RwLock<Vec<CdpTarget>>,
    connected_at_ms: u64,
    last_seen_ms: AtomicU64,
    tx: mpsc::UnboundedSender<Message>,
    pending: Mutex<HashMap<u64, oneshot::Sender<Result<Value>>>>,
}

impl ConnectedProfile {
    async fn snapshot_info(&self) -> ExtensionProfileInfo {
        ExtensionProfileInfo {
            profile_id: self.profile_id.clone(),
            profile_alias: self.profile_alias.read().await.clone(),
            browser: self.browser.read().await.clone(),
            extension_version: self.extension_version.read().await.clone(),
            tabs_count: self.tabs.read().await.len(),
            connected_at_ms: self.connected_at_ms,
            last_seen_ms: self.last_seen_ms.load(Ordering::Relaxed),
        }
    }

    async fn fail_all_pending(&self, reason: &str) {
        let mut pending = self.pending.lock().await;
        for (_, tx) in pending.drain() {
            let _ = tx.send(Err(anyhow!("{}", reason)));
        }
    }
}

struct BridgeInner {
    token: String,
    port: u16,
    token_path: Option<PathBuf>,
    next_req_id: AtomicU64,
    profiles: RwLock<HashMap<String, Arc<ConnectedProfile>>>,
    shutdown_tx: Mutex<Option<oneshot::Sender<()>>>,
}

/// Loopback-only (`127.0.0.1`) WebSocket server for PraxLink MV3 Chrome/Edge extensions.
#[derive(Clone)]
pub struct ExtensionBridge {
    inner: Arc<BridgeInner>,
}

impl ExtensionBridge {
    /// Bind strictly on `127.0.0.1:<port>` (pass `0` for an ephemeral test port) and spawn the WS accept loop.
    pub async fn bind(port: u16, token: String, token_path: Option<PathBuf>) -> Result<Self> {
        if token.trim().is_empty() {
            bail!("Browser extension bridge requires a non-empty Bearer token");
        }
        let addr = SocketAddr::from(([127, 0, 0, 1], port));
        let listener = TcpListener::bind(addr).await.with_context(|| {
            format!(
                "Failed to bind browser extension bridge on 127.0.0.1:{}",
                port
            )
        })?;
        let actual_port = listener.local_addr()?.port();
        let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();

        let bridge = Self {
            inner: Arc::new(BridgeInner {
                token,
                port: actual_port,
                token_path,
                next_req_id: AtomicU64::new(1),
                profiles: RwLock::new(HashMap::new()),
                shutdown_tx: Mutex::new(Some(shutdown_tx)),
            }),
        };

        let bg = bridge.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = &mut shutdown_rx => {
                        tracing::info!("Browser extension bridge on 127.0.0.1:{} stopped", bg.inner.port);
                        break;
                    }
                    accepted = listener.accept() => {
                        match accepted {
                            Ok((stream, peer)) => {
                                if !peer.ip().is_loopback() {
                                    tracing::warn!("Rejected non-loopback extension bridge peer: {}", peer);
                                    continue;
                                }
                                let conn_bridge = bg.clone();
                                tokio::spawn(async move {
                                    if let Err(e) = conn_bridge.handle_connection(stream).await {
                                        tracing::debug!("Browser extension bridge connection ended: {}", e);
                                    }
                                });
                            }
                            Err(e) => {
                                tracing::warn!("Browser extension bridge accept error: {}", e);
                                tokio::time::sleep(Duration::from_millis(200)).await;
                            }
                        }
                    }
                }
            }
        });

        Ok(bridge)
    }

    pub fn port(&self) -> u16 {
        self.inner.port
    }

    pub fn ws_url(&self) -> String {
        format!("ws://127.0.0.1:{}/ws", self.inner.port)
    }

    pub async fn shutdown(&self) {
        if let Some(tx) = self.inner.shutdown_tx.lock().await.take() {
            let _ = tx.send(());
        }
        let entries: Vec<Arc<ConnectedProfile>> = {
            let mut map = self.inner.profiles.write().await;
            map.drain().map(|(_, v)| v).collect()
        };
        for p in entries {
            p.fail_all_pending("Browser extension bridge shut down").await;
        }
    }

    pub async fn list_profiles(&self) -> Vec<ExtensionProfileInfo> {
        let entries: Vec<Arc<ConnectedProfile>> = {
            let map = self.inner.profiles.read().await;
            map.values().cloned().collect()
        };
        let mut out = Vec::with_capacity(entries.len());
        for p in entries {
            out.push(p.snapshot_info().await);
        }
        out.sort_by(|a, b| a.profile_alias.cmp(&b.profile_alias).then(a.profile_id.cmp(&b.profile_id)));
        out
    }

    pub async fn has_connected_profiles(&self) -> bool {
        !self.inner.profiles.read().await.is_empty()
    }

    pub async fn status(&self) -> BridgeStatus {
        BridgeStatus {
            running: true,
            port: Some(self.inner.port),
            ws_url: Some(self.ws_url()),
            token_path: self
                .inner
                .token_path
                .as_ref()
                .map(|p| p.display().to_string()),
            connected_profiles: self.list_profiles().await,
        }
    }

    pub async fn resolve_profile(&self, alias: Option<&str>) -> Result<(String, String)> {
        let entries: Vec<Arc<ConnectedProfile>> = {
            let map = self.inner.profiles.read().await;
            map.values().cloned().collect()
        };
        if entries.is_empty() {
            bail!(
                "EXTENSION_NOT_CONNECTED: No PraxLink browser extension is connected to ws://127.0.0.1:{}/ws. Load `apps/browser-extension` in Chrome/Edge (chrome://extensions -> Developer Mode -> Load unpacked) and configure the bridge token from '{}'.",
                self.inner.port,
                self.inner
                    .token_path
                    .as_ref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| BRIDGE_TOKEN_REL_PATH.to_string())
            );
        }

        if let Some(want) = alias.map(str::trim).filter(|s| !s.is_empty()) {
            let mut available = Vec::with_capacity(entries.len());
            for p in &entries {
                let pa = p.profile_alias.read().await.clone();
                if pa.eq_ignore_ascii_case(want) || p.profile_id == want {
                    return Ok((p.profile_id.clone(), pa));
                }
                available.push(format!("{} ({})", pa, p.profile_id));
            }
            bail!(
                "EXTENSION_PROFILE_NOT_FOUND: No connected browser extension profile matches '{}'. Connected profiles: [{}]",
                want,
                available.join(", ")
            );
        }

        let mut best = entries[0].clone();
        let mut best_seen = best.last_seen_ms.load(Ordering::Relaxed);
        for p in entries.iter().skip(1) {
            let seen = p.last_seen_ms.load(Ordering::Relaxed);
            if seen > best_seen {
                best = p.clone();
                best_seen = seen;
            }
        }
        let best_alias = best.profile_alias.read().await.clone();
        Ok((best.profile_id.clone(), best_alias))
    }

    pub async fn send_request(
        &self,
        profile_id: &str,
        op: &str,
        tab_id: Option<&str>,
        method: Option<&str>,
        params: Option<Value>,
        timeout_secs: u64,
    ) -> Result<Value> {
        let profile = {
            let map = self.inner.profiles.read().await;
            map.get(profile_id).cloned()
        }
        .ok_or_else(|| {
            anyhow!(
                "EXTENSION_DISCONNECTED: Browser extension profile '{}' is no longer connected",
                profile_id
            )
        })?;

        let req_id = self.inner.next_req_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        {
            let mut pending = profile.pending.lock().await;
            pending.insert(req_id, tx);
        }

        let mut payload = json!({
            "type": "request",
            "id": req_id,
            "op": op,
        });
        if let Some(tid) = tab_id {
            payload["tab_id"] = json!(tid);
        }
        if let Some(m) = method {
            payload["method"] = json!(m);
        }
        if let Some(p) = params {
            payload["params"] = p;
        }

        if let Err(e) = profile.tx.send(Message::Text(payload.to_string().into())) {
            profile.pending.lock().await.remove(&req_id);
            bail!(
                "EXTENSION_SEND_FAILED: could not send '{}' to profile '{}': {}",
                op,
                profile_id,
                e
            );
        }

        match tokio::time::timeout(Duration::from_secs(timeout_secs), rx).await {
            Ok(Ok(res)) => {
                profile.last_seen_ms.store(now_epoch_ms(), Ordering::Relaxed);
                res
            }
            Ok(Err(_)) => {
                profile.pending.lock().await.remove(&req_id);
                bail!(
                    "EXTENSION_DISCONNECTED: profile '{}' dropped connection before replying to '{}'",
                    profile_id,
                    op
                );
            }
            Err(_) => {
                profile.pending.lock().await.remove(&req_id);
                bail!(
                    "EXTENSION_TIMEOUT: '{}' timed out after {}s on profile '{}'",
                    op,
                    timeout_secs,
                    profile_id
                );
            }
        }
    }

    pub async fn list_tabs(&self, profile_id: &str) -> Result<Vec<CdpTarget>> {
        let res = self
            .send_request(profile_id, "list_tabs", None, None, None, DEFAULT_REQUEST_TIMEOUT_SECS)
            .await?;
        let tabs = parse_extension_tabs(&res);
        if let Some(p) = self.inner.profiles.read().await.get(profile_id) {
            *p.tabs.write().await = tabs.clone();
        }
        Ok(tabs)
    }

    pub async fn create_tab(&self, profile_id: &str, url: &str) -> Result<CdpTarget> {
        let target_url = if url.trim().is_empty() {
            "about:blank"
        } else {
            url.trim()
        };
        let res = self
            .send_request(
                profile_id,
                "create_tab",
                None,
                None,
                Some(json!({ "url": target_url })),
                DEFAULT_REQUEST_TIMEOUT_SECS,
            )
            .await?;
        Ok(CdpTarget {
            id: res
                .get("id")
                .map(json_id_to_string)
                .unwrap_or_default(),
            title: res
                .get("title")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            url: res
                .get("url")
                .and_then(|v| v.as_str())
                .unwrap_or(target_url)
                .to_string(),
            target_type: "page".to_string(),
            ws_url: None,
        })
    }

    pub async fn close_tab(&self, profile_id: &str, tab_id: &str) -> Result<bool> {
        let res = self
            .send_request(
                profile_id,
                "close_tab",
                Some(tab_id),
                None,
                None,
                DEFAULT_REQUEST_TIMEOUT_SECS,
            )
            .await?;
        Ok(res.get("closed").and_then(|v| v.as_bool()).unwrap_or(true))
    }

    pub async fn activate_tab(&self, profile_id: &str, tab_id: &str) -> Result<bool> {
        let res = self
            .send_request(
                profile_id,
                "activate_tab",
                Some(tab_id),
                None,
                None,
                DEFAULT_REQUEST_TIMEOUT_SECS,
            )
            .await?;
        Ok(res.get("activated").and_then(|v| v.as_bool()).unwrap_or(true))
    }

    pub async fn send_cdp(
        &self,
        profile_id: &str,
        tab_id: &str,
        method: &str,
        params: Value,
    ) -> Result<Value> {
        self.send_request(
            profile_id,
            "cdp",
            Some(tab_id),
            Some(method),
            Some(params),
            DEFAULT_REQUEST_TIMEOUT_SECS,
        )
        .await
    }

    pub async fn detach(&self, profile_id: &str, tab_id: Option<&str>) -> Result<Value> {
        self.send_request(
            profile_id,
            "detach",
            tab_id,
            None,
            None,
            DEFAULT_REQUEST_TIMEOUT_SECS,
        )
        .await
    }

    async fn handle_connection(&self, stream: TcpStream) -> Result<()> {
        let expected_token = self.inner.token.clone();
        let ws = accept_hdr_async(stream, move |req: &Request, resp: Response| {
            if let Some(host) = req.headers().get("host").and_then(|v| v.to_str().ok()) {
                if !is_loopback_host(host) {
                    let err = ErrorResponse::new(Some("Forbidden host".to_string()));
                    let mut err = err;
                    *err.status_mut() = StatusCode::FORBIDDEN;
                    return Err(err);
                }
            }
            let valid = extract_handshake_token(req)
                .map(|tok| constant_time_eq(tok.as_bytes(), expected_token.as_bytes()))
                .unwrap_or(false);
            if !valid {
                let mut err = ErrorResponse::new(Some("Unauthorized".to_string()));
                *err.status_mut() = StatusCode::UNAUTHORIZED;
                return Err(err);
            }
            Ok(resp)
        })
        .await
        .context("Extension WebSocket handshake failed")?;

        let (mut ws_sink, mut ws_stream) = ws.split();
        let (tx, mut rx) = mpsc::unbounded_channel::<Message>();

        let writer = tokio::spawn(async move {
            while let Some(msg) = rx.recv().await {
                if ws_sink.send(msg).await.is_err() {
                    break;
                }
            }
        });

        let mut registered: Option<Arc<ConnectedProfile>> = None;

        while let Some(frame) = ws_stream.next().await {
            match frame {
                Ok(Message::Text(text)) => {
                    let Ok(msg) = serde_json::from_str::<Value>(&text) else {
                        continue;
                    };
                    let msg_type = msg.get("type").and_then(|v| v.as_str()).unwrap_or("");
                    match msg_type {
                        "hello" => {
                            let pid = msg
                                .get("profile_id")
                                .and_then(|v| v.as_str())
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(|s| s.to_string())
                                .unwrap_or_else(|| {
                                    format!("ext_{}", &Uuid::new_v4().simple().to_string()[..8])
                                });
                            let alias = msg
                                .get("profile_alias")
                                .and_then(|v| v.as_str())
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .unwrap_or("default")
                                .to_string();
                            let browser = msg
                                .get("browser")
                                .and_then(|v| v.as_str())
                                .unwrap_or("chromium")
                                .to_string();
                            let ext_ver = msg
                                .get("extension_version")
                                .and_then(|v| v.as_str())
                                .unwrap_or("0.1.0")
                                .to_string();
                            let tabs = parse_extension_tabs(&msg);
                            let now = now_epoch_ms();

                            let profile = if let Some(existing) = registered.as_ref() {
                                *existing.profile_alias.write().await = alias.clone();
                                *existing.browser.write().await = browser;
                                *existing.extension_version.write().await = ext_ver;
                                *existing.tabs.write().await = tabs;
                                existing.last_seen_ms.store(now, Ordering::Relaxed);
                                existing.clone()
                            } else {
                                let p = Arc::new(ConnectedProfile {
                                    profile_id: pid.clone(),
                                    profile_alias: RwLock::new(alias.clone()),
                                    browser: RwLock::new(browser),
                                    extension_version: RwLock::new(ext_ver),
                                    tabs: RwLock::new(tabs),
                                    connected_at_ms: now,
                                    last_seen_ms: AtomicU64::new(now),
                                    tx: tx.clone(),
                                    pending: Mutex::new(HashMap::new()),
                                });
                                let prev = self.inner.profiles.write().await.insert(pid.clone(), p.clone());
                                if let Some(old) = prev {
                                    old.fail_all_pending("Replaced by reconnected extension session")
                                        .await;
                                }
                                registered = Some(p.clone());
                                p
                            };

                            let welcome = json!({
                                "type": "welcome",
                                "bridge_version": env!("CARGO_PKG_VERSION"),
                                "profile_id": profile.profile_id,
                                "profile_alias": alias,
                            });
                            let _ = tx.send(Message::Text(welcome.to_string().into()));
                        }
                        "tabs_update" => {
                            if let Some(ref p) = registered {
                                *p.tabs.write().await = parse_extension_tabs(&msg);
                                p.last_seen_ms.store(now_epoch_ms(), Ordering::Relaxed);
                            }
                        }
                        "pong" | "heartbeat" => {
                            if let Some(ref p) = registered {
                                p.last_seen_ms.store(now_epoch_ms(), Ordering::Relaxed);
                            }
                        }
                        "response" => {
                            if let Some(ref p) = registered {
                                p.last_seen_ms.store(now_epoch_ms(), Ordering::Relaxed);
                                if let Some(req_id) = msg.get("id").and_then(|v| v.as_u64()) {
                                    let waiter = p.pending.lock().await.remove(&req_id);
                                    if let Some(waiter) = waiter {
                                        let ok = msg
                                            .get("ok")
                                            .and_then(|v| v.as_bool())
                                            .unwrap_or(false);
                                        if ok {
                                            let res = msg
                                                .get("result")
                                                .cloned()
                                                .unwrap_or(Value::Null);
                                            let _ = waiter.send(Ok(res));
                                        } else {
                                            let err_msg = msg
                                                .get("error")
                                                .and_then(|v| v.as_str())
                                                .unwrap_or("Extension command failed");
                                            let _ = waiter.send(Err(anyhow!(
                                                "EXTENSION_CDP_ERROR: {}",
                                                err_msg
                                            )));
                                        }
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }
                Ok(Message::Ping(payload)) => {
                    if let Some(ref p) = registered {
                        p.last_seen_ms.store(now_epoch_ms(), Ordering::Relaxed);
                    }
                    let _ = tx.send(Message::Pong(payload));
                }
                Ok(Message::Close(_)) => break,
                Err(_) => break,
                _ => {}
            }
        }

        if let Some(profile) = registered {
            let mut map = self.inner.profiles.write().await;
            if let Some(cur) = map.get(&profile.profile_id) {
                if Arc::ptr_eq(cur, &profile) {
                    map.remove(&profile.profile_id);
                }
            }
            drop(map);
            profile
                .fail_all_pending("Browser extension disconnected")
                .await;
        }
        writer.abort();
        Ok(())
    }
}

fn json_id_to_string(v: &Value) -> String {
    if let Some(s) = v.as_str() {
        s.to_string()
    } else if let Some(n) = v.as_i64() {
        n.to_string()
    } else if let Some(u) = v.as_u64() {
        u.to_string()
    } else {
        String::new()
    }
}

fn parse_extension_tabs(val: &Value) -> Vec<CdpTarget> {
    let arr = val
        .get("tabs")
        .and_then(|v| v.as_array())
        .or_else(|| val.as_array());
    let Some(items) = arr else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            let id = item.get("id").map(json_id_to_string)?;
            if id.is_empty() {
                return None;
            }
            Some(CdpTarget {
                id,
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
                target_type: "page".to_string(),
                ws_url: None,
            })
        })
        .collect()
}

static GLOBAL_BRIDGE: OnceLock<RwLock<Option<ExtensionBridge>>> = OnceLock::new();

fn global_bridge_cell() -> &'static RwLock<Option<ExtensionBridge>> {
    GLOBAL_BRIDGE.get_or_init(|| RwLock::new(None))
}

/// Start (or return existing) process-global browser extension bridge strictly on `127.0.0.1:<port>`.
pub async fn start_global_bridge(workspace_root: &Path, port: u16) -> Result<BridgeStatus> {
    {
        let guard = global_bridge_cell().read().await;
        if let Some(ref existing) = *guard {
            return Ok(existing.status().await);
        }
    }
    let (token_path, token) = load_or_create_bridge_token(workspace_root)?;
    let bridge = ExtensionBridge::bind(port, token, Some(token_path)).await?;
    let status = bridge.status().await;
    let mut guard = global_bridge_cell().write().await;
    *guard = Some(bridge);
    Ok(status)
}

pub async fn global_bridge() -> Option<ExtensionBridge> {
    global_bridge_cell().read().await.clone()
}

pub async fn global_bridge_status() -> BridgeStatus {
    match global_bridge().await {
        Some(b) => b.status().await,
        None => BridgeStatus {
            running: false,
            port: None,
            ws_url: None,
            token_path: None,
            connected_profiles: Vec::new(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio_tungstenite::connect_async;

    #[tokio::test]
    async fn bridge_rejects_missing_or_wrong_token_and_accepts_valid_token() {
        let token = "a".repeat(64);
        let bridge = ExtensionBridge::bind(0, token.clone(), None).await.unwrap();
        let port = bridge.port();

        // Missing token -> rejected
        let no_tok = connect_async(format!("ws://127.0.0.1:{}/ws", port)).await;
        assert!(no_tok.is_err(), "missing token must be rejected");

        // Wrong token -> rejected
        let bad_tok = connect_async(format!("ws://127.0.0.1:{}/ws?token=wrong", port)).await;
        assert!(bad_tok.is_err(), "wrong token must be rejected");

        // Valid token -> accepted & hello registers profile
        let (mut ws, _) = connect_async(format!("ws://127.0.0.1:{}/ws?token={}", port, token))
            .await
            .expect("valid token must connect");
        ws.send(Message::Text(
            json!({
                "type": "hello",
                "profile_id": "prof-work",
                "profile_alias": "WorkEdge",
                "browser": "edge",
                "extension_version": "0.1.0",
                "tabs": [{ "id": "101", "title": "GitHub", "url": "https://github.com" }]
            })
            .to_string()
            .into(),
        ))
        .await
        .unwrap();

        let welcome = ws.next().await.unwrap().unwrap();
        let v: Value = serde_json::from_str(welcome.to_text().unwrap()).unwrap();
        assert_eq!(v["type"], "welcome");
        assert_eq!(v["profile_id"], "prof-work");

        let profiles = bridge.list_profiles().await;
        assert_eq!(profiles.len(), 1);
        assert_eq!(profiles[0].profile_alias, "WorkEdge");
        assert_eq!(profiles[0].tabs_count, 1);

        let (resolved_id, resolved_alias) = bridge.resolve_profile(Some("workedge")).await.unwrap();
        assert_eq!(resolved_id, "prof-work");
        assert_eq!(resolved_alias, "WorkEdge");

        bridge.shutdown().await;
    }

    #[tokio::test]
    async fn bridge_routes_multi_profile_and_cleans_up_timeouts() {
        let token = "b".repeat(64);
        let bridge = ExtensionBridge::bind(0, token.clone(), None).await.unwrap();
        let port = bridge.port();

        // Spawn mock extension #1 ("personal") that answers CDP requests
        let url = format!("ws://127.0.0.1:{}/ws?token={}", port, token);
        let (mut ws1, _) = connect_async(&url).await.unwrap();
        ws1.send(Message::Text(
            json!({
                "type": "hello",
                "profile_id": "p1",
                "profile_alias": "personal",
                "browser": "chrome",
                "extension_version": "0.1.0",
                "tabs": []
            })
            .to_string()
            .into(),
        ))
        .await
        .unwrap();
        let _ = ws1.next().await; // welcome

        let ext1_task = tokio::spawn(async move {
            while let Some(Ok(Message::Text(txt))) = ws1.next().await {
                let req: Value = serde_json::from_str(&txt).unwrap();
                if req["type"] == "request" {
                    let id = req["id"].as_u64().unwrap();
                    let op = req["op"].as_str().unwrap_or("");
                    let resp = if op == "list_tabs" {
                        json!({
                            "type": "response",
                            "id": id,
                            "ok": true,
                            "result": { "tabs": [{ "id": "77", "title": "Docs", "url": "https://example.com" }] }
                        })
                    } else if op == "cdp" && req["method"] == "Runtime.evaluate" {
                        json!({
                            "type": "response",
                            "id": id,
                            "ok": true,
                            "result": { "result": { "value": "hello-from-extension" } }
                        })
                    } else {
                        json!({ "type": "response", "id": id, "ok": true, "result": {} })
                    };
                    let _ = ws1.send(Message::Text(resp.to_string().into())).await;
                }
            }
        });

        // Spawn mock extension #2 ("silent") that never replies, to test timeout cleanup
        let (mut ws2, _) = connect_async(&url).await.unwrap();
        ws2.send(Message::Text(
            json!({
                "type": "hello",
                "profile_id": "p2",
                "profile_alias": "silent",
                "browser": "edge",
                "extension_version": "0.1.0",
                "tabs": []
            })
            .to_string()
            .into(),
        ))
        .await
        .unwrap();
        let _ = ws2.next().await; // welcome

        // Route to personal
        let (pid1, _) = bridge.resolve_profile(Some("personal")).await.unwrap();
        let tabs = bridge.list_tabs(&pid1).await.unwrap();
        assert_eq!(tabs.len(), 1);
        assert_eq!(tabs[0].id, "77");

        let eval = bridge
            .send_cdp(&pid1, "77", "Runtime.evaluate", json!({ "expression": "1+1" }))
            .await
            .unwrap();
        assert_eq!(eval["result"]["value"], "hello-from-extension");

        // Route to silent -> must time out cleanly and remove pending entry
        let (pid2, _) = bridge.resolve_profile(Some("silent")).await.unwrap();
        let err = bridge
            .send_request(&pid2, "cdp", Some("1"), Some("Page.reload"), Some(json!({})), 1)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("EXTENSION_TIMEOUT"));

        let pending_left = {
            let map = bridge.inner.profiles.read().await;
            let len = map.get(&pid2).unwrap().pending.lock().await.len();
            len
        };
        assert_eq!(pending_left, 0, "timed-out request must be cleaned up");

        ext1_task.abort();
        drop(ws2);
        bridge.shutdown().await;
    }
}
