use axum::{
    extract::State,
    http::{header, HeaderMap, StatusCode},
    Json,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    net::{IpAddr, UdpSocket},
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::sync::RwLock;
use uuid::Uuid;

use crate::{events::ConsoleEvent, HubState};

const DEFAULT_TTL_SEC: u64 = 300;
const MIN_TTL_SEC: u64 = 60;
const MAX_TTL_SEC: u64 = 900;
const MAX_ACTIVE_TICKETS: usize = 32;

#[derive(Debug, Clone)]
pub struct PairingTicket {
    pub code: String,
    pub hub_ws_url: String,
    pub node_id: Option<String>,
    pub trust_node: bool,
    pub expires_at: Instant,
    pub expires_at_ms: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct HubCandidate {
    pub label: String,
    pub ws_url: String,
    pub kind: &'static str,
}

#[derive(Clone, Default)]
pub struct PairingManager {
    tickets: Arc<RwLock<HashMap<String, PairingTicket>>>,
}

impl PairingManager {
    pub async fn create(
        &self,
        hub_ws_url: String,
        node_id: Option<String>,
        trust_node: bool,
        ttl_sec: u64,
    ) -> PairingTicket {
        let ttl = ttl_sec.clamp(MIN_TTL_SEC, MAX_TTL_SEC);
        let code = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
        let now = Instant::now();
        let expires_at = now + Duration::from_secs(ttl);
        let expires_at_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64
            + ttl * 1000;

        let ticket = PairingTicket {
            code: code.clone(),
            hub_ws_url,
            node_id,
            trust_node,
            expires_at,
            expires_at_ms,
        };

        let mut map = self.tickets.write().await;
        map.retain(|_, t| t.expires_at > now);
        if map.len() >= MAX_ACTIVE_TICKETS {
            if let Some(oldest_key) = map
                .iter()
                .min_by_key(|(_, t)| t.expires_at)
                .map(|(k, _)| k.clone())
            {
                map.remove(&oldest_key);
            }
        }
        map.insert(code, ticket.clone());
        ticket
    }

    pub async fn claim(&self, code: &str) -> Option<PairingTicket> {
        let trimmed = code.trim();
        if trimmed.is_empty() {
            return None;
        }
        let now = Instant::now();
        let mut map = self.tickets.write().await;
        map.retain(|_, t| t.expires_at > now);
        map.remove(trimmed).filter(|t| t.expires_at > now)
    }
}

#[derive(Debug, Deserialize, Default)]
pub struct CreatePairingPayload {
    pub hub_url: Option<String>,
    pub node_id: Option<String>,
    #[serde(default)]
    pub trust_node: bool,
    pub ttl_sec: Option<u64>,
}

#[derive(Debug, Deserialize)]
pub struct ClaimPairingPayload {
    pub code: String,
    pub device_model: Option<String>,
    pub node_id: Option<String>,
}

pub fn sanitize_node_id(raw: &str) -> Option<String> {
    let cleaned: String = raw
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches(|c| c == '-' || c == '.' || c == '_');
    if trimmed.is_empty() {
        return None;
    }
    let truncated: String = trimmed.chars().take(64).collect();
    Some(truncated)
}

pub fn normalize_hub_ws_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let with_ws = if let Some(rest) = trimmed.strip_prefix("https://") {
        format!("wss://{}", rest)
    } else if let Some(rest) = trimmed.strip_prefix("http://") {
        format!("ws://{}", rest)
    } else if trimmed.starts_with("wss://") || trimmed.starts_with("ws://") {
        trimmed.to_string()
    } else if !trimmed.contains("://") {
        format!("ws://{}", trimmed)
    } else {
        return None;
    };

    let without_query = with_ws.split(&['?', '#'][..]).next().unwrap_or(&with_ws);
    let trimmed_slash = without_query.trim_end_matches('/');
    let after_scheme = trimmed_slash
        .strip_prefix("wss://")
        .or_else(|| trimmed_slash.strip_prefix("ws://"))?;
    if after_scheme.is_empty() || after_scheme.starts_with('/') {
        return None;
    }

    if trimmed_slash.ends_with("/ws/node") {
        Some(trimmed_slash.to_string())
    } else {
        Some(format!("{}/ws/node", trimmed_slash))
    }
}

pub fn ws_to_http_base(ws_url: &str) -> String {
    let http = if let Some(rest) = ws_url.strip_prefix("wss://") {
        format!("https://{}", rest)
    } else if let Some(rest) = ws_url.strip_prefix("ws://") {
        format!("http://{}", rest)
    } else {
        ws_url.to_string()
    };
    http.trim_end_matches('/')
        .strip_suffix("/ws/node")
        .unwrap_or(http.trim_end_matches('/'))
        .to_string()
}

pub fn percent_encode_query(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 16);
    for b in input.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*b as char);
            }
            _ => {
                out.push_str(&format!("%{:02X}", b));
            }
        }
    }
    out
}

pub fn build_pairing_uri(hub_ws_url: &str, code: &str, node_id: Option<&str>) -> String {
    let mut uri = format!(
        "praxlink://pair?hub={}&code={}",
        percent_encode_query(hub_ws_url),
        percent_encode_query(code)
    );
    if let Some(id) = node_id.filter(|s| !s.trim().is_empty()) {
        uri.push_str("&id=");
        uri.push_str(&percent_encode_query(id));
    }
    uri
}

fn is_loopback_host_str(host: &str) -> bool {
    let bare = if host.starts_with('[') {
        host.split(']').next().unwrap_or("").trim_start_matches('[')
    } else {
        host.split(':').next().unwrap_or("")
    };
    matches!(bare, "127.0.0.1" | "localhost" | "::1" | "0.0.0.0")
}

fn detect_lan_ipv4() -> Option<String> {
    let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
    if socket.connect("8.8.8.8:80").is_err() && socket.connect("1.1.1.1:80").is_err() {
        return None;
    }
    match socket.local_addr().ok()?.ip() {
        IpAddr::V4(v4) if !v4.is_loopback() && !v4.is_unspecified() => Some(v4.to_string()),
        _ => None,
    }
}

async fn collect_hub_candidates(state: &HubState, headers: &HeaderMap) -> Vec<HubCandidate> {
    let mut out: Vec<HubCandidate> = Vec::new();
    let mut seen = std::collections::HashSet::<String>::new();

    let mut push_unique = |label: String, ws_url: String, kind: &'static str| {
        if seen.insert(ws_url.clone()) {
            out.push(HubCandidate {
                label,
                ws_url,
                kind,
            });
        }
    };

    let raw_host = headers
        .get("x-forwarded-host")
        .or_else(|| headers.get(header::HOST))
        .and_then(|v| v.to_str().ok())
        .map(|s| s.split(',').next().unwrap_or(s).trim().to_string())
        .filter(|s| !s.is_empty());

    let proto = headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.split(',').next().unwrap_or(s).trim().to_ascii_lowercase())
        .or_else(|| {
            headers
                .get(header::ORIGIN)
                .and_then(|v| v.to_str().ok())
                .and_then(|o| o.split("://").next().map(|s| s.to_ascii_lowercase()))
        });

    if let Some(ref host) = raw_host {
        if !is_loopback_host_str(host) {
            let scheme = match proto.as_deref() {
                Some("https") | Some("wss") => "wss",
                _ => "ws",
            };
            if let Some(ws) = normalize_hub_ws_url(&format!("{}://{}", scheme, host)) {
                push_unique(format!("Current Host ({})", host), ws, "host");
            }
        }
    }

    let snapshot = state.addons.list_snapshot(None).await;
    if let Some(addons) = snapshot.get("addons").and_then(|v| v.as_array()) {
        for item in addons {
            if let Some(pub_url) = item.get("public_url").and_then(|v| v.as_str()) {
                if !pub_url.trim().is_empty() {
                    if let Some(ws) = normalize_hub_ws_url(pub_url) {
                        let name = item
                            .get("display_name")
                            .and_then(|v| v.as_str())
                            .unwrap_or("Tunnel");
                        push_unique(format!("{} ({})", name, pub_url), ws, "tunnel");
                    }
                }
            }
        }
    }

    let port = state.addons.local_port();
    if let Some(lan_ip) = detect_lan_ipv4() {
        let ws = format!("ws://{}:{}/ws/node", lan_ip, port);
        push_unique(format!("LAN ({}:{})", lan_ip, port), ws, "lan");
    }

    if let Some(host) = raw_host {
        if is_loopback_host_str(&host) {
            if let Some(ws) = normalize_hub_ws_url(&format!("ws://{}", host)) {
                push_unique(
                    format!("Loopback ({} - adb reverse only)", host),
                    ws,
                    "loopback",
                );
            }
        }
    } else {
        push_unique(
            format!("Loopback (127.0.0.1:{} - adb reverse only)", port),
            format!("ws://127.0.0.1:{}/ws/node", port),
            "loopback",
        );
    }

    out
}

pub async fn handle_create_pairing(
    State(state): State<HubState>,
    headers: HeaderMap,
    payload: Option<Json<CreatePairingPayload>>,
) -> (StatusCode, Json<Value>) {
    let req = payload.map(|p| p.0).unwrap_or_default();
    let candidates = collect_hub_candidates(&state, &headers).await;

    let hub_ws_url = match req.hub_url.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(custom) => match normalize_hub_ws_url(custom) {
            Some(url) => url,
            None => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({
                        "ok": false,
                        "error": "Invalid hub_url; expected ws, wss, http, or https URL"
                    })),
                );
            }
        },
        None => candidates
            .first()
            .map(|c| c.ws_url.clone())
            .unwrap_or_else(|| format!("ws://127.0.0.1:{}/ws/node", state.addons.local_port())),
    };

    let preset_node_id = req.node_id.as_deref().and_then(sanitize_node_id);
    let ttl_sec = req
        .ttl_sec
        .unwrap_or(DEFAULT_TTL_SEC)
        .clamp(MIN_TTL_SEC, MAX_TTL_SEC);

    let ticket = state
        .pairing
        .create(
            hub_ws_url.clone(),
            preset_node_id.clone(),
            req.trust_node,
            ttl_sec,
        )
        .await;

    let code_prefix: String = ticket.code.chars().take(8).collect();
    let hub_http_url = ws_to_http_base(&ticket.hub_ws_url);
    let qr_uri = build_pairing_uri(&ticket.hub_ws_url, &ticket.code, preset_node_id.as_deref());

    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "code": ticket.code,
            "code_prefix": code_prefix,
            "ttl_sec": ttl_sec,
            "expires_at_ms": ticket.expires_at_ms,
            "hub_ws_url": ticket.hub_ws_url,
            "hub_http_url": hub_http_url,
            "qr_uri": qr_uri,
            "node_id": preset_node_id,
            "trust_node": ticket.trust_node,
            "candidates": candidates,
        })),
    )
}

pub async fn handle_claim_pairing(
    State(state): State<HubState>,
    Json(payload): Json<ClaimPairingPayload>,
) -> (StatusCode, Json<Value>) {
    let Some(ticket) = state.pairing.claim(&payload.code).await else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({
                "ok": false,
                "error": "Invalid, expired, or already used pairing code"
            })),
        );
    };

    let device_model = payload
        .device_model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(64).collect::<String>());

    let final_node_id = ticket
        .node_id
        .clone()
        .or_else(|| payload.node_id.as_deref().and_then(sanitize_node_id))
        .or_else(|| {
            device_model
                .as_deref()
                .and_then(|m| sanitize_node_id(&format!("android-{}", m.to_ascii_lowercase())))
        })
        .unwrap_or_else(|| format!("android-{}", &Uuid::new_v4().simple().to_string()[..6]));

    if ticket.trust_node {
        if let Err(e) = state.storage.set_node_trusted(&final_node_id, true).await {
            tracing::warn!(
                "Failed persisting trusted node {} during pairing: {}",
                final_node_id,
                e
            );
        }
        state.approvals.set_node_trusted(&final_node_id, true).await;
    }

    let code_prefix: String = ticket.code.chars().take(8).collect();
    let _ = state.event_tx.send(ConsoleEvent::PairingClaimed {
        code_prefix: code_prefix.clone(),
        node_id: final_node_id.clone(),
        device_model: device_model.clone().unwrap_or_default(),
        trusted: ticket.trust_node,
    });

    tracing::info!(
        code_prefix = %code_prefix,
        node_id = %final_node_id,
        trusted = ticket.trust_node,
        "Android node claimed pairing ticket"
    );

    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "hub_ws_url": ticket.hub_ws_url,
            "node_token": state.auth.node_token,
            "node_id": final_node_id,
            "trusted": ticket.trust_node,
        })),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_hub_ws_url_handles_schemes() {
        let host = "myhub.local";
        assert_eq!(
            normalize_hub_ws_url(&format!("https://{}", host)),
            Some(format!("wss://{}/ws/node", host))
        );
        assert_eq!(
            normalize_hub_ws_url(&format!("wss://{}/ws/node/", host)),
            Some(format!("wss://{}/ws/node", host))
        );
        assert_eq!(
            normalize_hub_ws_url(&format!("http://{}:3399", host)),
            Some(format!("ws://{}:3399/ws/node", host))
        );
        assert_eq!(
            normalize_hub_ws_url(&format!("{}:3399", host)),
            Some(format!("ws://{}:3399/ws/node", host))
        );
        assert_eq!(normalize_hub_ws_url(&format!("ftp://{}", host)), None);
        assert_eq!(normalize_hub_ws_url("   "), None);
    }

    #[test]
    fn build_uri_and_http_base_roundtrip() {
        let host = "myhub.local";
        let ws = format!("wss://{}/ws/node", host);
        assert_eq!(ws_to_http_base(&ws), format!("https://{}", host));
        let uri = build_pairing_uri(&ws, "abc123", Some("android-demo"));
        assert!(uri.starts_with("praxlink://pair?hub="));
        assert!(uri.contains("&code=abc123&id=android-demo"));
    }

    #[test]
    fn sanitize_node_id_strips_unsafe_chars() {
        assert_eq!(
            sanitize_node_id("  Redmi K70 Pro! "),
            Some("Redmi-K70-Pro".to_string())
        );
        assert_eq!(sanitize_node_id("///"), None);
    }

    #[tokio::test]
    async fn pairing_ticket_is_single_use() {
        let mgr = PairingManager::default();
        let t = mgr
            .create(
                format!("wss://myhub.local/ws/node"),
                Some("android-test".to_string()),
                true,
                120,
            )
            .await;
        assert_eq!(t.code.len(), 64);

        let first = mgr.claim(&t.code).await;
        assert!(first.is_some());
        assert_eq!(first.unwrap().node_id.as_deref(), Some("android-test"));

        let second = mgr.claim(&t.code).await;
        assert!(second.is_none());
    }
}
