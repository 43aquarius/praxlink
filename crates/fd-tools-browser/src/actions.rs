use crate::bridge::{global_bridge, global_bridge_status};
use crate::cdp::{
    activate_tab, close_tab, create_tab, list_targets, parse_key_combo, resolve_cdp_endpoint,
    CdpEndpoint, CdpSession,
};
use crate::profile::{
    delete_managed_profile, list_profiles, prune_profile_cache, resolve_profile, ResolvedProfile,
};
use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};
use std::path::Path;
use std::time::Duration;

fn opt_str<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key)
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn opt_bool(args: &Value, key: &str, default: bool) -> bool {
    args.get(key).and_then(|v| v.as_bool()).unwrap_or(default)
}

fn opt_u64(args: &Value, key: &str, default: u64) -> u64 {
    args.get(key).and_then(|v| v.as_u64()).unwrap_or(default)
}

fn has_explicit_cdp_args(args: &Value) -> bool {
    args.get("debug_port").is_some()
        || opt_str(args, "profile_dir").is_some()
        || opt_str(args, "profile_name").is_some()
        || opt_str(args, "profile_mode").is_some()
        || opt_bool(args, "auto_launch", false)
        || opt_bool(args, "headless", false)
}

async fn resolve_extension_endpoint(profile_alias: Option<&str>) -> Result<(CdpEndpoint, bool)> {
    let bridge = global_bridge().await.ok_or_else(|| {
        anyhow!(
            "EXTENSION_BRIDGE_DISABLED: Browser extension bridge is not running on this node. Restart without `--browser-bridge-port 0`."
        )
    })?;
    let (profile_id, resolved_alias) = bridge.resolve_profile(profile_alias).await?;
    Ok((
        CdpEndpoint::ExtensionBridge {
            profile_id,
            profile_alias: resolved_alias,
            bridge_port: bridge.port(),
        },
        false,
    ))
}

async fn resolve_browser_endpoint(
    args: &Value,
    prof: &ResolvedProfile,
    allow_auto_launch: bool,
    initial_url: Option<&str>,
) -> Result<(CdpEndpoint, bool)> {
    let backend = opt_str(args, "backend")
        .unwrap_or("auto")
        .to_ascii_lowercase();
    let profile_alias = opt_str(args, "profile_alias");

    match backend.as_str() {
        "extension" => resolve_extension_endpoint(profile_alias).await,
        "cdp" => resolve_cdp_endpoint(prof, allow_auto_launch, initial_url).await,
        "auto" => {
            if profile_alias.is_some() {
                return resolve_extension_endpoint(profile_alias).await;
            }
            if !allow_auto_launch && !has_explicit_cdp_args(args) {
                if let Some(bridge) = global_bridge().await {
                    if bridge.has_connected_profiles().await {
                        let (profile_id, resolved_alias) = bridge.resolve_profile(None).await?;
                        return Ok((
                            CdpEndpoint::ExtensionBridge {
                                profile_id,
                                profile_alias: resolved_alias,
                                bridge_port: bridge.port(),
                            },
                            false,
                        ));
                    }
                }
            }
            resolve_cdp_endpoint(prof, allow_auto_launch, initial_url).await
        }
        other => bail!(
            "Invalid browser backend '{}': expected 'auto', 'cdp', or 'extension'",
            other
        ),
    }
}

async fn eval_json(session: &mut CdpSession, expression: &str) -> Result<Value> {
    let res = session
        .call(
            "Runtime.evaluate",
            json!({
                "expression": expression,
                "returnByValue": true,
                "awaitPromise": true
            }),
        )
        .await?;

    if let Some(exc) = res.get("exceptionDetails") {
        let msg = exc
            .pointer("/exception/description")
            .or_else(|| exc.get("text"))
            .and_then(|v| v.as_str())
            .unwrap_or("JavaScript evaluation exception");
        bail!("BROWSER_EVAL_ERROR: {}", msg);
    }

    Ok(res
        .pointer("/result/value")
        .cloned()
        .unwrap_or(Value::Null))
}

pub async fn capture_hud_snapshot(
    session: &mut CdpSession,
    max_elements: usize,
    text_limit: usize,
) -> Result<Value> {
    let js = format!(
        r#"(() => {{
            const maxEls = {max_els};
            const textLimit = {text_lim};
            const vw = Math.max(window.innerWidth || document.documentElement.clientWidth || 1, 1);
            const vh = Math.max(window.innerHeight || document.documentElement.clientHeight || 1, 1);
            const selector = 'a[href],button,input,textarea,select,[role="button"],[role="link"],[role="textbox"],[role="combobox"],[role="checkbox"],[role="radio"],[role="tab"],[role="menuitem"],[contenteditable="true"],[tabindex]:not([tabindex="-1"])';
            const nodes = Array.from(document.querySelectorAll(selector));
            const items = [];
            let seq = 0;
            for (const el of nodes) {{
                if (items.length >= maxEls) break;
                const style = window.getComputedStyle(el);
                if (!style || style.display === 'none' || style.visibility === 'hidden' || parseFloat(style.opacity || '1') === 0) continue;
                const rect = el.getBoundingClientRect();
                if (rect.width < 2 || rect.height < 2) continue;
                seq += 1;
                const refId = 'e' + seq;
                el.setAttribute('data-praxlink-ref', refId);
                const cx = rect.left + rect.width / 2;
                const cy = rect.top + rect.height / 2;
                const inViewport = rect.bottom >= 0 && rect.right >= 0 && rect.top <= vh && rect.left <= vw;
                const nx = Math.max(0, Math.min(1000, Math.round((cx / vw) * 1000)));
                const ny = Math.max(0, Math.min(1000, Math.round((cy / vh) * 1000)));
                const tag = el.tagName.toLowerCase();
                const text = (el.innerText || el.value || el.getAttribute('aria-label') || el.getAttribute('title') || el.placeholder || '').replace(/\s+/g, ' ').trim().slice(0, 100);
                const entry = {{
                    ref: refId,
                    tag,
                    text,
                    norm: [nx, ny],
                    box: {{
                        x: Math.round(rect.left),
                        y: Math.round(rect.top),
                        w: Math.round(rect.width),
                        h: Math.round(rect.height)
                    }},
                    in_viewport: inViewport
                }};
                const role = el.getAttribute('role');
                if (role) entry.role = role;
                const typ = el.getAttribute('type');
                if (typ) entry.type = typ;
                const ph = el.getAttribute('placeholder');
                if (ph) entry.placeholder = ph.slice(0, 60);
                const aria = el.getAttribute('aria-label');
                if (aria) entry.aria_label = aria.slice(0, 80);
                if (tag === 'a' && el.href) entry.href = String(el.href).slice(0, 160);
                if (el.disabled) entry.disabled = true;
                if (typeof el.checked === 'boolean' && (typ === 'checkbox' || typ === 'radio')) entry.checked = el.checked;
                items.push(entry);
            }}
            const bodyText = textLimit > 0
                ? ((document.body && document.body.innerText) || '').replace(/\s+/g, ' ').trim().slice(0, textLimit)
                : '';
            return JSON.stringify({{
                title: document.title || '',
                url: location.href || '',
                viewport: {{
                    width: vw,
                    height: vh,
                    scroll_x: Math.round(window.scrollX || 0),
                    scroll_y: Math.round(window.scrollY || 0),
                    scroll_height: Math.round(document.documentElement.scrollHeight || vh)
                }},
                interactive_count: items.length,
                interactive: items,
                text_excerpt: bodyText
            }});
        }})()"#,
        max_els = max_elements.clamp(1, 300),
        text_lim = text_limit.min(8000)
    );

    let val = eval_json(session, &js).await?;
    let raw = val.as_str().unwrap_or("{}");
    let mut parsed: Value = serde_json::from_str(raw).unwrap_or_else(|_| json!({ "raw": raw }));
    if let Some(obj) = parsed.as_object_mut() {
        obj.insert("tab_id".into(), json!(session.target.id));
    }
    Ok(parsed)
}

async fn capture_raw_screenshot(session: &mut CdpSession, full_page: bool) -> Result<Value> {
    let mut params = json!({
        "format": "png",
        "fromSurface": true
    });
    if full_page {
        params["captureBeyondViewport"] = json!(true);
    }
    let shot = session.call("Page.captureScreenshot", params).await?;
    let b64 = shot
        .get("data")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow!("Page.captureScreenshot returned no image data"))?;

    let meta = eval_json(
        session,
        r#"JSON.stringify({
            title: document.title || '',
            url: location.href || '',
            viewport: {
                width: window.innerWidth || 0,
                height: window.innerHeight || 0
            }
        })"#,
    )
    .await
    .ok()
    .and_then(|v| v.as_str().and_then(|s| serde_json::from_str::<Value>(s).ok()))
    .unwrap_or_else(|| json!({}));

    Ok(json!({
        "ok": true,
        "tab_id": session.target.id,
        "title": meta.get("title").and_then(|v| v.as_str()).unwrap_or(&session.target.title),
        "url": meta.get("url").and_then(|v| v.as_str()).unwrap_or(&session.target.url),
        "viewport": meta.get("viewport").cloned().unwrap_or_else(|| json!({})),
        "base64": b64,
    }))
}

async fn resolve_target_point(
    session: &mut CdpSession,
    args: &Value,
    require_target: bool,
) -> Result<Option<(f64, f64, Value)>> {
    if let Some(raw_ref) = opt_str(args, "ref_id").or_else(|| opt_str(args, "ref")) {
        let ref_clean = raw_ref.trim_start_matches('@');
        let ref_json = serde_json::to_string(ref_clean)?;
        let js = format!(
            r#"(() => {{
                const el = document.querySelector('[data-praxlink-ref=' + JSON.stringify({ref_id}) + ']');
                if (!el) return JSON.stringify({{ found: false }});
                el.scrollIntoView({{ block: 'center', inline: 'center', behavior: 'instant' }});
                const r = el.getBoundingClientRect();
                return JSON.stringify({{
                    found: true,
                    x: r.left + r.width / 2,
                    y: r.top + r.height / 2,
                    tag: el.tagName.toLowerCase(),
                    text: (el.innerText || el.value || el.placeholder || '').trim().slice(0, 80)
                }});
            }})()"#,
            ref_id = ref_json
        );
        let val = eval_json(session, &js).await?;
        let parsed: Value = serde_json::from_str(val.as_str().unwrap_or("{}"))?;
        if !parsed.get("found").and_then(|v| v.as_bool()).unwrap_or(false) {
            bail!(
                "STALE_REF: element ref '{}' not found in current DOM. Call `browser_snapshot` first to refresh refs.",
                ref_clean
            );
        }
        let x = parsed["x"].as_f64().unwrap_or(0.0);
        let y = parsed["y"].as_f64().unwrap_or(0.0);
        return Ok(Some((
            x,
            y,
            json!({ "by": "ref_id", "ref_id": ref_clean, "tag": parsed["tag"], "text": parsed["text"] }),
        )));
    }

    if let Some(selector) = opt_str(args, "selector") {
        let sel_json = serde_json::to_string(selector)?;
        let js = format!(
            r#"(() => {{
                const el = document.querySelector({sel});
                if (!el) return JSON.stringify({{ found: false }});
                el.scrollIntoView({{ block: 'center', inline: 'center', behavior: 'instant' }});
                const r = el.getBoundingClientRect();
                return JSON.stringify({{
                    found: true,
                    x: r.left + r.width / 2,
                    y: r.top + r.height / 2,
                    tag: el.tagName.toLowerCase(),
                    text: (el.innerText || el.value || el.placeholder || '').trim().slice(0, 80)
                }});
            }})()"#,
            sel = sel_json
        );
        let val = eval_json(session, &js).await?;
        let parsed: Value = serde_json::from_str(val.as_str().unwrap_or("{}"))?;
        if !parsed.get("found").and_then(|v| v.as_bool()).unwrap_or(false) {
            bail!("ELEMENT_NOT_FOUND: CSS selector '{}' matched no element", selector);
        }
        let x = parsed["x"].as_f64().unwrap_or(0.0);
        let y = parsed["y"].as_f64().unwrap_or(0.0);
        return Ok(Some((
            x,
            y,
            json!({ "by": "selector", "selector": selector, "tag": parsed["tag"], "text": parsed["text"] }),
        )));
    }

    if let (Some(nx), Some(ny)) = (
        args.get("x").and_then(|v| v.as_f64()),
        args.get("y").and_then(|v| v.as_f64()),
    ) {
        let vp_val = eval_json(
            session,
            r#"JSON.stringify({ w: window.innerWidth || 1280, h: window.innerHeight || 800 })"#,
        )
        .await?;
        let vp: Value = serde_json::from_str(vp_val.as_str().unwrap_or("{}"))?;
        let vw = vp["w"].as_f64().unwrap_or(1280.0).max(1.0);
        let vh = vp["h"].as_f64().unwrap_or(800.0).max(1.0);
        let px = (nx.clamp(0.0, 1000.0) / 1000.0) * vw;
        let py = (ny.clamp(0.0, 1000.0) / 1000.0) * vh;
        return Ok(Some((
            px,
            py,
            json!({ "by": "coords", "norm": [nx, ny], "css_px": [px.round(), py.round()] }),
        )));
    }

    if require_target {
        bail!("Missing target: provide `ref_id`, `selector`, or normalized `(x, y)` coordinates (0..1000)");
    }
    Ok(None)
}

async fn dispatch_mouse(session: &mut CdpSession, x: f64, y: f64, kind: &str) -> Result<()> {
    session
        .call(
            "Input.dispatchMouseEvent",
            json!({
                "type": "mouseMoved",
                "x": x,
                "y": y,
                "button": "none",
                "clickCount": 0
            }),
        )
        .await?;

    if kind == "hover" {
        return Ok(());
    }

    let (button, clicks) = match kind {
        "click" => ("left", 1u32),
        "double_click" => ("left", 2u32),
        "right_click" => ("right", 1u32),
        "middle_click" => ("middle", 1u32),
        other => bail!(
            "Invalid click kind '{}': expected click, double_click, right_click, middle_click, or hover",
            other
        ),
    };

    for click_num in 1..=clicks {
        session
            .call(
                "Input.dispatchMouseEvent",
                json!({
                    "type": "mousePressed",
                    "x": x,
                    "y": y,
                    "button": button,
                    "clickCount": click_num
                }),
            )
            .await?;
        session
            .call(
                "Input.dispatchMouseEvent",
                json!({
                    "type": "mouseReleased",
                    "x": x,
                    "y": y,
                    "button": button,
                    "clickCount": click_num
                }),
            )
            .await?;
    }
    Ok(())
}

async fn dispatch_key(session: &mut CdpSession, combo: &str) -> Result<()> {
    let parsed = parse_key_combo(combo)?;
    let down_type = if parsed.text.is_some() && parsed.modifiers == 0 {
        "keyDown"
    } else {
        "rawKeyDown"
    };

    let mut down = json!({
        "type": down_type,
        "modifiers": parsed.modifiers,
        "key": parsed.key,
        "code": parsed.code,
        "windowsVirtualKeyCode": parsed.windows_vk,
        "nativeVirtualKeyCode": parsed.windows_vk,
    });
    if let Some(ref txt) = parsed.text {
        down["text"] = json!(txt);
        down["unmodifiedText"] = json!(txt);
    }
    session.call("Input.dispatchKeyEvent", down).await?;

    let up = json!({
        "type": "keyUp",
        "modifiers": parsed.modifiers,
        "key": parsed.key,
        "code": parsed.code,
        "windowsVirtualKeyCode": parsed.windows_vk,
        "nativeVirtualKeyCode": parsed.windows_vk,
    });
    session.call("Input.dispatchKeyEvent", up).await?;
    Ok(())
}

async fn attach_post_action_views(
    session: &mut CdpSession,
    args: &Value,
    payload: &mut Value,
) -> Result<()> {
    let ret_snap = opt_bool(args, "return_snapshot", false);
    let ret_shot = opt_bool(args, "return_screenshot", false);
    if !ret_snap && !ret_shot {
        return Ok(());
    }
    let wait_ms = opt_u64(args, "post_action_wait_ms", 250).min(5000);
    if wait_ms > 0 {
        tokio::time::sleep(Duration::from_millis(wait_ms)).await;
    }
    if ret_snap {
        let snap = capture_hud_snapshot(session, 120, 1200).await?;
        payload["post_snapshot"] = snap;
    }
    if ret_shot {
        let shot = capture_raw_screenshot(session, false).await?;
        payload["post_action_screenshot"] = shot;
    }
    Ok(())
}

pub async fn exec_browser_launch(workspace_root: &Path, args: &Value) -> Result<Value> {
    let prof = resolve_profile(workspace_root, args)?;
    let initial_url = opt_str(args, "url");
    let (endpoint, launched) = resolve_browser_endpoint(args, &prof, true, initial_url).await?;
    let tabs = list_targets(&endpoint).await.unwrap_or_default();

    let mut out = json!({
        "ok": true,
        "launched": launched,
        "profile_mode": prof.mode.as_str(),
        "profile_name": prof.profile_name,
        "profile_dir": prof.profile_dir.as_ref().map(|p| p.display().to_string()),
        "browser": prof.browser.as_str(),
        "headless": prof.headless,
        "debug_port": endpoint.port(),
        "transport": endpoint.transport_kind(),
        "tabs_count": tabs.len(),
        "tabs": tabs.iter().map(|t| json!({
            "id": t.id,
            "title": t.title,
            "url": t.url
        })).collect::<Vec<_>>(),
    });
    if let CdpEndpoint::ExtensionBridge {
        ref profile_id,
        ref profile_alias,
        bridge_port,
    } = endpoint
    {
        out["backend"] = json!("extension");
        out["profile_id"] = json!(profile_id);
        out["profile_alias"] = json!(profile_alias);
        out["bridge_port"] = json!(bridge_port);
    }
    Ok(out)
}

pub async fn exec_browser_profiles(workspace_root: &Path, args: &Value) -> Result<Value> {
    let action = opt_str(args, "action").unwrap_or("list");
    match action {
        "list" => {
            let mut val = list_profiles(workspace_root)?;
            val["extension_bridge"] = serde_json::to_value(global_bridge_status().await)?;
            Ok(val)
        }
        "prune_cache" => {
            let name = opt_str(args, "profile_name");
            let dry_run = opt_bool(args, "dry_run", false);
            prune_profile_cache(workspace_root, name, dry_run)
        }
        "delete" => {
            let name = opt_str(args, "profile_name");
            let ephemeral_port = if opt_str(args, "profile_mode") == Some("ephemeral") {
                Some(opt_u64(args, "debug_port", 9222) as u16)
            } else {
                None
            };
            delete_managed_profile(workspace_root, name, ephemeral_port)
        }
        other => bail!(
            "Invalid browser_profiles action '{}': expected 'list', 'prune_cache', or 'delete'",
            other
        ),
    }
}

pub async fn exec_browser_tabs(workspace_root: &Path, args: &Value) -> Result<Value> {
    let prof = resolve_profile(workspace_root, args)?;
    let (endpoint, launched) = resolve_browser_endpoint(args, &prof, false, None).await?;
    let action = opt_str(args, "action").unwrap_or("list");

    match action {
        "list" => {
            let tabs = list_targets(&endpoint).await?;
            Ok(json!({
                "ok": true,
                "action": "list",
                "debug_port": endpoint.port(),
                "profile_mode": prof.mode.as_str(),
                "launched": launched,
                "count": tabs.len(),
                "tabs": tabs.iter().map(|t| json!({
                    "id": t.id,
                    "title": t.title,
                    "url": t.url
                })).collect::<Vec<_>>(),
            }))
        }
        "new" => {
            let url = opt_str(args, "url").unwrap_or("about:blank");
            let tab = create_tab(&endpoint, url).await?;
            Ok(json!({
                "ok": true,
                "action": "new",
                "debug_port": endpoint.port(),
                "tab": { "id": tab.id, "title": tab.title, "url": tab.url }
            }))
        }
        "close" => {
            let tid = opt_str(args, "tab_id")
                .ok_or_else(|| anyhow!("action='close' requires `tab_id`"))?;
            let closed = close_tab(&endpoint, tid).await?;
            Ok(json!({
                "ok": closed,
                "action": "close",
                "tab_id": tid
            }))
        }
        "activate" => {
            let tid = opt_str(args, "tab_id")
                .ok_or_else(|| anyhow!("action='activate' requires `tab_id`"))?;
            let activated = activate_tab(&endpoint, tid).await?;
            Ok(json!({
                "ok": activated,
                "action": "activate",
                "tab_id": tid
            }))
        }
        other => bail!(
            "Invalid browser_tabs action '{}': expected 'list', 'new', 'close', or 'activate'",
            other
        ),
    }
}

pub async fn exec_browser_navigate_snapshot(workspace_root: &Path, args: &Value) -> Result<Value> {
    let target_url = opt_str(args, "url")
        .ok_or_else(|| anyhow!("browser_navigate_snapshot requires non-empty `url`"))?;
    let prof = resolve_profile(workspace_root, args)?;
    let (endpoint, _) = resolve_browser_endpoint(args, &prof, false, None).await?;
    let mut session = CdpSession::attach_tab(&endpoint, opt_str(args, "tab_id")).await?;

    session
        .call("Page.navigate", json!({ "url": target_url }))
        .await?;
    let wait_ms = opt_u64(args, "wait_ms", 1200).min(15000);
    if wait_ms > 0 {
        tokio::time::sleep(Duration::from_millis(wait_ms)).await;
    }

    let max_elements = opt_u64(args, "max_elements", 120) as usize;
    let text_limit = opt_u64(args, "text_limit", 1200) as usize;
    let mut snap = capture_hud_snapshot(&mut session, max_elements, text_limit).await?;
    if opt_bool(args, "return_screenshot", false) {
        let shot = capture_raw_screenshot(&mut session, false).await?;
        snap["post_action_screenshot"] = shot;
    }
    Ok(snap)
}

pub async fn exec_browser_snapshot(workspace_root: &Path, args: &Value) -> Result<Value> {
    let prof = resolve_profile(workspace_root, args)?;
    let (endpoint, _) = resolve_browser_endpoint(args, &prof, false, None).await?;
    let mut session = CdpSession::attach_tab(&endpoint, opt_str(args, "tab_id")).await?;
    let max_elements = opt_u64(args, "max_elements", 120) as usize;
    let text_limit = opt_u64(args, "text_limit", 1500) as usize;
    capture_hud_snapshot(&mut session, max_elements, text_limit).await
}

pub async fn exec_browser_screenshot(workspace_root: &Path, args: &Value) -> Result<Value> {
    let prof = resolve_profile(workspace_root, args)?;
    let (endpoint, _) = resolve_browser_endpoint(args, &prof, false, None).await?;
    let mut session = CdpSession::attach_tab(&endpoint, opt_str(args, "tab_id")).await?;
    let full_page = opt_bool(args, "full_page", false);
    capture_raw_screenshot(&mut session, full_page).await
}

pub async fn exec_browser_click(workspace_root: &Path, args: &Value) -> Result<Value> {
    let prof = resolve_profile(workspace_root, args)?;
    let (endpoint, _) = resolve_browser_endpoint(args, &prof, false, None).await?;
    let mut session = CdpSession::attach_tab(&endpoint, opt_str(args, "tab_id")).await?;
    let (x, y, target_meta) = resolve_target_point(&mut session, args, true).await?
        .ok_or_else(|| anyhow!("Failed to resolve click target"))?;
    let kind = opt_str(args, "kind").unwrap_or("click");

    dispatch_mouse(&mut session, x, y, kind).await?;

    let mut out = json!({
        "ok": true,
        "action": kind,
        "tab_id": session.target.id,
        "target": target_meta,
        "dispatched_at": [x.round(), y.round()],
        "non_intrusive": true
    });
    attach_post_action_views(&mut session, args, &mut out).await?;
    Ok(out)
}

pub async fn exec_browser_type(workspace_root: &Path, args: &Value) -> Result<Value> {
    let text = args
        .get("text")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow!("browser_type requires `text`"))?;
    let prof = resolve_profile(workspace_root, args)?;
    let (endpoint, _) = resolve_browser_endpoint(args, &prof, false, None).await?;
    let mut session = CdpSession::attach_tab(&endpoint, opt_str(args, "tab_id")).await?;

    let focused_target = if let Some((x, y, meta)) = resolve_target_point(&mut session, args, false).await?
    {
        dispatch_mouse(&mut session, x, y, "click").await?;
        Some(meta)
    } else {
        None
    };

    if opt_bool(args, "clear", false) {
        let _ = eval_json(
            &mut session,
            r#"(() => {
                const el = document.activeElement;
                if (!el) return false;
                if ('value' in el && typeof el.value === 'string') {
                    const proto = Object.getPrototypeOf(el);
                    const desc = Object.getOwnPropertyDescriptor(proto, 'value');
                    if (desc && desc.set) desc.set.call(el, '');
                    else el.value = '';
                    el.dispatchEvent(new Event('input', { bubbles: true }));
                    return true;
                }
                if (el.isContentEditable) {
                    const sel = window.getSelection();
                    const range = document.createRange();
                    range.selectNodeContents(el);
                    sel.removeAllRanges();
                    sel.addRange(range);
                    document.execCommand('delete', false);
                    return true;
                }
                return false;
            })()"#,
        )
        .await;
    }

    // Input.insertText injects directly into Blink without touching the OS clipboard or OS keyboard focus.
    session
        .call("Input.insertText", json!({ "text": text }))
        .await?;

    let submit = opt_bool(args, "submit", false);
    if submit {
        dispatch_key(&mut session, "Enter").await?;
    }

    let mut out = json!({
        "ok": true,
        "action": "type",
        "tab_id": session.target.id,
        "chars_inserted": text.chars().count(),
        "submit": submit,
        "target": focused_target,
        "non_intrusive": true
    });
    attach_post_action_views(&mut session, args, &mut out).await?;
    Ok(out)
}

pub async fn exec_browser_press(workspace_root: &Path, args: &Value) -> Result<Value> {
    let combo = opt_str(args, "combo")
        .or_else(|| opt_str(args, "key"))
        .ok_or_else(|| anyhow!("browser_press requires `combo` (e.g. 'Enter', 'Escape', 'Ctrl+A')"))?;
    let prof = resolve_profile(workspace_root, args)?;
    let (endpoint, _) = resolve_browser_endpoint(args, &prof, false, None).await?;
    let mut session = CdpSession::attach_tab(&endpoint, opt_str(args, "tab_id")).await?;

    dispatch_key(&mut session, combo).await?;

    let mut out = json!({
        "ok": true,
        "action": "press",
        "combo": combo,
        "tab_id": session.target.id,
        "non_intrusive": true
    });
    attach_post_action_views(&mut session, args, &mut out).await?;
    Ok(out)
}

pub async fn exec_browser_scroll(workspace_root: &Path, args: &Value) -> Result<Value> {
    let prof = resolve_profile(workspace_root, args)?;
    let (endpoint, _) = resolve_browser_endpoint(args, &prof, false, None).await?;
    let mut session = CdpSession::attach_tab(&endpoint, opt_str(args, "tab_id")).await?;

    let direction = opt_str(args, "direction").unwrap_or("down");
    let amount = args
        .get("amount")
        .and_then(|v| v.as_f64())
        .unwrap_or(500.0)
        .clamp(1.0, 10000.0);

    let (x, y) = if let Some((px, py, _)) = resolve_target_point(&mut session, args, false).await? {
        (px, py)
    } else {
        let vp_val = eval_json(
            &mut session,
            r#"JSON.stringify({ w: window.innerWidth || 1280, h: window.innerHeight || 800 })"#,
        )
        .await?;
        let vp: Value = serde_json::from_str(vp_val.as_str().unwrap_or("{}"))?;
        (
            vp["w"].as_f64().unwrap_or(1280.0) / 2.0,
            vp["h"].as_f64().unwrap_or(800.0) / 2.0,
        )
    };

    let (dx, dy) = match direction {
        "down" => (0.0, amount),
        "up" => (0.0, -amount),
        "right" => (amount, 0.0),
        "left" => (-amount, 0.0),
        other => bail!(
            "Invalid scroll direction '{}': expected up, down, left, or right",
            other
        ),
    };

    session
        .call(
            "Input.dispatchMouseEvent",
            json!({
                "type": "mouseWheel",
                "x": x,
                "y": y,
                "deltaX": dx,
                "deltaY": dy
            }),
        )
        .await?;

    let mut out = json!({
        "ok": true,
        "action": "scroll",
        "direction": direction,
        "delta": [dx, dy],
        "at": [x.round(), y.round()],
        "tab_id": session.target.id,
        "non_intrusive": true
    });
    attach_post_action_views(&mut session, args, &mut out).await?;
    Ok(out)
}

pub async fn exec_browser_eval(workspace_root: &Path, args: &Value) -> Result<Value> {
    let expression = opt_str(args, "expression")
        .ok_or_else(|| anyhow!("browser_eval requires non-empty `expression`"))?;
    let prof = resolve_profile(workspace_root, args)?;
    let (endpoint, _) = resolve_browser_endpoint(args, &prof, false, None).await?;
    let mut session = CdpSession::attach_tab(&endpoint, opt_str(args, "tab_id")).await?;
    let value = eval_json(&mut session, expression).await?;

    Ok(json!({
        "ok": true,
        "tab_id": session.target.id,
        "value": value
    }))
}
