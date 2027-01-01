pub mod actions;
pub mod bridge;
pub mod cdp;
pub mod profile;

use anyhow::{bail, Result};
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};

pub use cdp::{list_tabs_http as list_tabs, CdpTarget};

#[derive(Debug, Clone)]
pub struct BrowserOptions {
    pub debug_port: u16,
    pub auto_launch: bool,
    pub profile_dir: Option<PathBuf>,
}

impl Default for BrowserOptions {
    fn default() -> Self {
        Self {
            debug_port: profile::DEFAULT_DEBUG_PORT,
            auto_launch: false,
            profile_dir: None,
        }
    }
}

/// Backwards-compatible wrapper for direct Rust callers.
pub async fn browser_navigate_and_snapshot(debug_port: u16, target_url: &str) -> Result<Value> {
    browser_navigate_and_snapshot_with_opts(
        BrowserOptions {
            debug_port,
            ..Default::default()
        },
        target_url,
    )
    .await
}

/// Backwards-compatible wrapper for direct Rust callers.
pub async fn browser_navigate_and_snapshot_with_opts(
    opts: BrowserOptions,
    target_url: &str,
) -> Result<Value> {
    let ws = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let mut args = json!({
        "url": target_url,
        "debug_port": opts.debug_port,
        "auto_launch": opts.auto_launch,
    });
    if let Some(dir) = opts.profile_dir {
        args["profile_mode"] = json!("custom");
        args["profile_dir"] = json!(dir.display().to_string());
    }
    actions::exec_browser_navigate_snapshot(&ws, &args).await
}

pub fn is_browser_tool(name: &str) -> bool {
    matches!(
        name,
        "browser_launch"
            | "browser_profiles"
            | "browser_tabs"
            | "browser_navigate_snapshot"
            | "browser_snapshot"
            | "browser_screenshot"
            | "browser_click"
            | "browser_type"
            | "browser_press"
            | "browser_scroll"
            | "browser_eval"
    )
}

pub async fn exec_browser_tool(
    workspace_root: &Path,
    tool: &str,
    args: &Value,
) -> Result<String> {
    let val = match tool {
        "browser_launch" => actions::exec_browser_launch(workspace_root, args).await?,
        "browser_profiles" => actions::exec_browser_profiles(workspace_root, args).await?,
        "browser_tabs" => actions::exec_browser_tabs(workspace_root, args).await?,
        "browser_navigate_snapshot" => {
            actions::exec_browser_navigate_snapshot(workspace_root, args).await?
        }
        "browser_snapshot" => actions::exec_browser_snapshot(workspace_root, args).await?,
        "browser_screenshot" => actions::exec_browser_screenshot(workspace_root, args).await?,
        "browser_click" => actions::exec_browser_click(workspace_root, args).await?,
        "browser_type" => actions::exec_browser_type(workspace_root, args).await?,
        "browser_press" => actions::exec_browser_press(workspace_root, args).await?,
        "browser_scroll" => actions::exec_browser_scroll(workspace_root, args).await?,
        "browser_eval" => actions::exec_browser_eval(workspace_root, args).await?,
        _ => bail!("Unknown browser tool: {}", tool),
    };
    Ok(val.to_string())
}

fn common_connection_props() -> Map<String, Value> {
    let mut m = Map::new();
    m.insert(
        "node".into(),
        json!({ "type": "string", "description": "Target node id (default: local)" }),
    );
    m.insert(
        "backend".into(),
        json!({
            "type": "string",
            "enum": ["auto", "cdp", "extension"],
            "default": "auto",
            "description": "Browser transport backend: 'auto' (use connected PraxLink MV3 browser extension when no explicit CDP flags are passed, otherwise fall back to CDP), 'extension' (reverse-connected MV3 extension via chrome.debugger with navigator.webdriver=false), or 'cdp' (direct Chrome/Edge --remote-debugging-port)"
        }),
    );
    m.insert(
        "profile_alias".into(),
        json!({
            "type": "string",
            "description": "Target browser profile alias (or profile_id) when routing through the PraxLink browser extension bridge (e.g. 'Work', 'Personal')"
        }),
    );
    m.insert(
        "profile_mode".into(),
        json!({
            "type": "string",
            "enum": ["isolated", "default", "ephemeral", "custom"],
            "default": "isolated",
            "description": "Browser profile strategy: 'isolated' (.praxlink-browser-profile or named subdir), 'default' (attach to OS default Edge/Chrome via DevToolsActivePort with 0 extra disk space), 'ephemeral' (clean temp profile), or 'custom' (explicit profile_dir)"
        }),
    );
    m.insert(
        "profile_name".into(),
        json!({
            "type": "string",
            "description": "Optional isolated profile name (default uses .praxlink-browser-profile; named uses .praxlink-browser-profiles/<name>)"
        }),
    );
    m.insert(
        "profile_dir".into(),
        json!({
            "type": "string",
            "description": "Explicit browser user-data-dir (for profile_mode='custom', or workspace-relative path)"
        }),
    );
    m.insert(
        "browser".into(),
        json!({
            "type": "string",
            "enum": ["auto", "edge", "chrome"],
            "default": "auto",
            "description": "Preferred browser binary/profile family"
        }),
    );
    m.insert(
        "debug_port".into(),
        json!({ "type": "integer", "default": 9222, "description": "CDP remote debugging port" }),
    );
    m.insert(
        "auto_launch".into(),
        json!({ "type": "boolean", "default": false, "description": "Automatically launch an isolated/ephemeral/custom CDP browser if port is not listening" }),
    );
    m.insert(
        "headless".into(),
        json!({ "type": "boolean", "default": false, "description": "Launch in invisible '--headless=new' mode when auto-launching" }),
    );
    m.insert(
        "tab_id".into(),
        json!({ "type": "string", "description": "Optional target tab ID (or unique prefix) from browser_tabs" }),
    );
    m
}

fn vision_props() -> Map<String, Value> {
    let mut m = Map::new();
    m.insert(
        "max_edge".into(),
        json!({ "type": "integer", "default": 1280, "minimum": 240, "maximum": 4096 }),
    );
    m.insert(
        "jpeg_quality".into(),
        json!({ "type": "integer", "default": 72, "minimum": 20, "maximum": 95 }),
    );
    m.insert(
        "crop".into(),
        json!({
            "type": "array",
            "items": { "type": "integer", "minimum": 0, "maximum": 1000 },
            "minItems": 4,
            "maxItems": 4
        }),
    );
    m.insert("grid".into(), json!({ "type": "boolean", "default": false }));
    m.insert(
        "include_base64".into(),
        json!({ "type": "boolean", "default": false }),
    );
    m
}

fn post_action_props() -> Map<String, Value> {
    let mut m = vision_props();
    m.insert(
        "post_action_wait_ms".into(),
        json!({ "type": "integer", "default": 250, "minimum": 0, "maximum": 5000 }),
    );
    m.insert(
        "return_snapshot".into(),
        json!({ "type": "boolean", "default": false, "description": "Return a fresh DOM HUD snapshot after the action" }),
    );
    m.insert(
        "return_screenshot".into(),
        json!({ "type": "boolean", "default": false, "description": "Return a fresh offscreen compositor screenshot after the action" }),
    );
    m
}

fn merge_props(sets: Vec<Map<String, Value>>) -> Value {
    let mut out = Map::new();
    for s in sets {
        for (k, v) in s {
            out.insert(k, v);
        }
    }
    Value::Object(out)
}

pub fn browser_tool_schemas() -> Vec<Value> {
    vec![
        json!({
            "name": "browser_launch",
            "description": "Launch or attach to a non-intrusive CDP-controlled Chrome/Edge browser instance. Supports 'isolated' (dedicated workspace profile with 32MB cache cap and anti-throttling flags), 'default' (attach directly to OS default browser via DevToolsActivePort with 0 MB extra storage), 'ephemeral', and 'custom' profiles.",
            "inputSchema": {
                "type": "object",
                "properties": merge_props(vec![
                    common_connection_props(),
                    serde_json::from_value(json!({
                        "url": { "type": "string", "description": "Optional initial URL when launching a new browser window" }
                    })).unwrap()
                ])
            }
        }),
        json!({
            "name": "browser_profiles",
            "description": "Manage PraxLink browser profiles, extension bridge status, and disk usage: 'list' (show connected MV3 extension profiles, OS default browsers' CDP readiness, and managed isolated profiles with reclaimable cache size), 'prune_cache' (safely delete Cache/Code Cache/models while preserving Cookies, Local Storage, IndexedDB, and logins), or 'delete' (L2 approval, remove an isolated/ephemeral profile).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "node": { "type": "string", "description": "Target node id (default: local)" },
                    "action": { "type": "string", "enum": ["list", "prune_cache", "delete"], "default": "list" },
                    "profile_name": { "type": "string", "description": "Target isolated profile name (default: .praxlink-browser-profile)" },
                    "profile_mode": { "type": "string", "enum": ["isolated", "ephemeral"], "default": "isolated" },
                    "debug_port": { "type": "integer", "default": 9222, "description": "Port tag when deleting an ephemeral profile" },
                    "dry_run": { "type": "boolean", "default": false, "description": "Preview bytes to be freed without deleting (for prune_cache)" }
                },
                "required": ["action"]
            }
        }),
        json!({
            "name": "browser_tabs",
            "description": "List, open, close, or activate browser tabs purely via CDP without stealing OS window focus.",
            "inputSchema": {
                "type": "object",
                "properties": merge_props(vec![
                    common_connection_props(),
                    serde_json::from_value(json!({
                        "action": { "type": "string", "enum": ["list", "new", "close", "activate"], "default": "list" },
                        "url": { "type": "string", "description": "URL for action='new' (default: about:blank)" }
                    })).unwrap()
                ]),
                "required": ["action"]
            }
        }),
        json!({
            "name": "browser_navigate_snapshot",
            "description": "Navigate a CDP-attached Chrome/Edge tab to a URL and return a compact interactive HUD DOM snapshot with [ref=eN] element IDs and 0..1000 coordinates, without touching OS focus or mouse.",
            "inputSchema": {
                "type": "object",
                "properties": merge_props(vec![
                    common_connection_props(),
                    vision_props(),
                    serde_json::from_value(json!({
                        "url": { "type": "string" },
                        "wait_ms": { "type": "integer", "default": 1200, "minimum": 0, "maximum": 15000 },
                        "max_elements": { "type": "integer", "default": 120, "minimum": 1, "maximum": 300 },
                        "text_limit": { "type": "integer", "default": 1200, "minimum": 0, "maximum": 8000 },
                        "return_screenshot": { "type": "boolean", "default": false }
                    })).unwrap()
                ]),
                "required": ["url"]
            }
        }),
        json!({
            "name": "browser_snapshot",
            "description": "Read a compact HUD DOM snapshot of the current tab (interactive elements tagged with stable ref='eN', normalized 0..1000 coords, viewport, and visible text excerpt) via CDP without navigating or stealing OS focus.",
            "inputSchema": {
                "type": "object",
                "properties": merge_props(vec![
                    common_connection_props(),
                    serde_json::from_value(json!({
                        "max_elements": { "type": "integer", "default": 120, "minimum": 1, "maximum": 300 },
                        "text_limit": { "type": "integer", "default": 1500, "minimum": 0, "maximum": 8000 }
                    })).unwrap()
                ])
            }
        }),
        json!({
            "name": "browser_screenshot",
            "description": "Capture an offscreen compositor screenshot of the target browser tab via CDP Page.captureScreenshot (works even when occluded, backgrounded, or headless) and return compressed JPEG as MCP ImageContent.",
            "inputSchema": {
                "type": "object",
                "properties": merge_props(vec![
                    common_connection_props(),
                    vision_props(),
                    serde_json::from_value(json!({
                        "full_page": { "type": "boolean", "default": false, "description": "Capture beyond viewport height" }
                    })).unwrap()
                ])
            }
        }),
        json!({
            "name": "browser_click",
            "description": "Non-intrusive AI mouse click via CDP Input.dispatchMouseEvent (never moves the physical OS cursor or steals OS focus). Target by ref_id ('e5' from browser_snapshot), CSS selector, or normalized 0..1000 (x, y).",
            "inputSchema": {
                "type": "object",
                "properties": merge_props(vec![
                    common_connection_props(),
                    post_action_props(),
                    serde_json::from_value(json!({
                        "ref_id": { "type": "string", "description": "Element ref from browser_snapshot (e.g. 'e5')" },
                        "selector": { "type": "string", "description": "CSS selector fallback" },
                        "x": { "type": "number", "minimum": 0, "maximum": 1000, "description": "Normalized horizontal coordinate (0..1000)" },
                        "y": { "type": "number", "minimum": 0, "maximum": 1000, "description": "Normalized vertical coordinate (0..1000)" },
                        "kind": { "type": "string", "enum": ["click", "double_click", "right_click", "middle_click", "hover"], "default": "click" }
                    })).unwrap()
                ])
            }
        }),
        json!({
            "name": "browser_type",
            "description": "Non-intrusive AI text input via CDP Input.insertText (supports CJK/Unicode, never touches OS clipboard or steals OS keyboard focus). Optionally clicks/focuses ref_id, selector, or (x, y) first.",
            "inputSchema": {
                "type": "object",
                "properties": merge_props(vec![
                    common_connection_props(),
                    post_action_props(),
                    serde_json::from_value(json!({
                        "text": { "type": "string", "description": "Text to insert directly into the focused browser input" },
                        "ref_id": { "type": "string", "description": "Optional element ref to click/focus before typing" },
                        "selector": { "type": "string", "description": "Optional CSS selector to click/focus before typing" },
                        "x": { "type": "number", "minimum": 0, "maximum": 1000 },
                        "y": { "type": "number", "minimum": 0, "maximum": 1000 },
                        "clear": { "type": "boolean", "default": false, "description": "Clear existing input value before inserting text" },
                        "submit": { "type": "boolean", "default": false, "description": "Send Enter key after inserting text" }
                    })).unwrap()
                ]),
                "required": ["text"]
            }
        }),
        json!({
            "name": "browser_press",
            "description": "Non-intrusive AI keyboard press or shortcut combo via CDP Input.dispatchKeyEvent (e.g. 'Enter', 'Escape', 'Tab', 'Ctrl+A', 'PageDown') without touching OS focus.",
            "inputSchema": {
                "type": "object",
                "properties": merge_props(vec![
                    common_connection_props(),
                    post_action_props(),
                    serde_json::from_value(json!({
                        "combo": { "type": "string", "description": "Key or modifier combo such as 'Enter', 'Escape', 'Ctrl+A', 'ArrowDown'" }
                    })).unwrap()
                ]),
                "required": ["combo"]
            }
        }),
        json!({
            "name": "browser_scroll",
            "description": "Non-intrusive AI mouse wheel scroll via CDP Input.dispatchMouseEvent (mouseWheel) without moving the physical OS cursor or stealing focus.",
            "inputSchema": {
                "type": "object",
                "properties": merge_props(vec![
                    common_connection_props(),
                    post_action_props(),
                    serde_json::from_value(json!({
                        "direction": { "type": "string", "enum": ["up", "down", "left", "right"], "default": "down" },
                        "amount": { "type": "number", "default": 500, "minimum": 1, "maximum": 10000, "description": "Scroll delta in CSS pixels" },
                        "ref_id": { "type": "string", "description": "Optional element ref to scroll over" },
                        "selector": { "type": "string", "description": "Optional CSS selector to scroll over" },
                        "x": { "type": "number", "minimum": 0, "maximum": 1000 },
                        "y": { "type": "number", "minimum": 0, "maximum": 1000 }
                    })).unwrap()
                ])
            }
        }),
        json!({
            "name": "browser_eval",
            "description": "Evaluate a JavaScript expression inside the target browser tab via CDP Runtime.evaluate (supports Promises) and return its JSON value.",
            "inputSchema": {
                "type": "object",
                "properties": merge_props(vec![
                    common_connection_props(),
                    serde_json::from_value(json!({
                        "expression": { "type": "string", "description": "JavaScript expression to evaluate in the page context" }
                    })).unwrap()
                ]),
                "required": ["expression"]
            }
        }),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browser_tool_schemas_match_is_browser_tool_registry() {
        let schemas = browser_tool_schemas();
        assert_eq!(schemas.len(), 11);
        for s in &schemas {
            let name = s["name"].as_str().expect("tool name must be string");
            assert!(is_browser_tool(name), "missing tool {} in is_browser_tool", name);
            assert!(
                s["inputSchema"]["properties"].get("node").is_some(),
                "tool {} should support cluster node routing",
                name
            );
        }
        assert!(!is_browser_tool("desktop_click"));
    }
}
