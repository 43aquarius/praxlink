#![recursion_limit = "256"]

pub mod determinism;
pub mod guard;
pub mod virtual_display;

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};

pub const MIN_SNAPSHOT_TEXT_LIMIT: usize = 16;
pub const DEFAULT_SNAPSHOT_TEXT_LIMIT: usize = 256;
pub const MAX_SNAPSHOT_TEXT_LIMIT: usize = 4000;
pub const MIN_SNAPSHOT_MAX_TREE_NODES: usize = 10;
pub const DEFAULT_SNAPSHOT_MAX_TREE_NODES: usize = 400;
pub const MAX_SNAPSHOT_MAX_TREE_NODES: usize = 2000;

pub const DEFAULT_REPEAT_MAX_ATTEMPTS: usize = 5;
pub const HARD_MAX_REPEAT_ATTEMPTS: usize = 10;
pub const DEFAULT_REPEAT_INTERVAL_MS: u64 = 200;
pub const MAX_REPEAT_INTERVAL_MS: u64 = 5000;
pub const MAX_REPEAT_SUBSTEPS: usize = 4;

pub const fn is_embedded() -> bool {
    cfg!(feature = "embedded")
}

/// Initialize OS desktop automation runtime (idempotent, safe to call multiple times).
/// On Windows, registers process-wide COM MTA via `CoIncrementMTAUsage`, sets
/// Per-Monitor-V2 DPI awareness, and installs the Windows private-file backend so
/// Tokio worker threads can create bounded `CUIAutomation8` clients without `CO_E_NOTINITIALIZED`.
pub fn init_desktop_runtime() -> Result<()> {
    #[cfg(all(feature = "embedded", target_os = "windows"))]
    {
        agent_desktop_windows::bootstrap_hosted_library().map_err(|e| {
            anyhow::anyhow!(
                "Windows COM/MTA desktop runtime bootstrap failed: {} (ensure running in an interactive desktop session)",
                e
            )
        })?;
    }
    Ok(())
}

pub fn desktop_tool_schemas() -> Vec<Value> {
    #[cfg(feature = "embedded")]
    {
        vec![
            json!({
                "name": "desktop_snapshot",
                "description": "Read the OS accessibility tree of a desktop application window and return interactive elements with @snapshot:eN refs, tree_status ('rich' | 'thin' | 'empty'), and a stable frame_hash. Pass previous_frame to omit the full tree when the window has not changed.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "node": { "type": "string", "description": "Target node id (default: local)" },
                        "app": { "type": "string", "description": "Application name (e.g. 'Finder', 'Notepad', 'Chrome')" },
                        "window_id": { "type": "string", "description": "Specific window ID from desktop_list_windows" },
                        "interactive_only": { "type": "boolean", "default": true },
                        "compact": { "type": "boolean", "default": true },
                        "skeleton": { "type": "boolean", "default": false },
                        "max_depth": { "type": "integer", "default": 8, "minimum": 1, "maximum": 20 },
                        "text_limit": { "type": "integer", "default": 256, "minimum": 16, "maximum": 4000, "description": "Max characters kept per node text field (name/text/title/value/description/row_text) to prevent oversized snapshots" },
                        "max_tree_nodes": { "type": "integer", "default": 400, "minimum": 10, "maximum": 2000, "description": "Max accessibility tree nodes traversed/returned per snapshot" },
                        "root_ref": { "type": "string", "description": "Optional @snapshot:eN ref to drill into" },
                        "previous_frame": { "type": "string", "description": "Optional frame_hash from an earlier desktop_snapshot; if unchanged, returns unchanged=true without repeating the tree" },
                        "screen": { "type": "integer", "minimum": 0, "description": "Optional display index (Android: 1 auto-creates VirtualDisplay)" },
                        "virtual_display": { "type": "boolean", "default": false, "description": "Target Android background VirtualDisplay" },
                        "timeout_ms": { "type": "integer" }
                    }
                }
            }),
            json!({
                "name": "desktop_find",
                "description": "Search accessibility elements by text, name, role, value, description, or native_id without dumping the entire window tree.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "node": { "type": "string" },
                        "app": { "type": "string", "description": "Application name" },
                        "window_id": { "type": "string", "description": "Specific window ID" },
                        "root_ref": { "type": "string", "description": "Optional @snapshot:eN subtree root" },
                        "text": { "type": "string", "description": "Match text across name/value/description" },
                        "name": { "type": "string", "description": "Match accessibility name" },
                        "role": { "type": "string", "description": "Match accessibility role (e.g. 'button', 'textfield')" },
                        "value": { "type": "string", "description": "Match element value" },
                        "description": { "type": "string", "description": "Match accessibility description" },
                        "native_id": { "type": "string", "description": "Match native automation ID" },
                        "near_text": { "type": "string", "description": "Optional anchor text on the same row/band to locate a nearby action or element" },
                        "include_context": { "type": "boolean", "default": true, "description": "Include parent_ref, row_text, and nearby_actions context for each match (Android)" },
                        "exact": { "type": "boolean", "default": false },
                        "limit": { "type": "integer", "default": 20, "minimum": 1, "maximum": 100 },
                        "first": { "type": "boolean", "default": false },
                        "count": { "type": "boolean", "default": false },
                        "screen": { "type": "integer", "minimum": 0 },
                        "virtual_display": { "type": "boolean", "default": false },
                        "timeout_ms": { "type": "integer" }
                    }
                }
            }),
            json!({
                "name": "desktop_click",
                "description": "Click (or double/right/triple-click, hover, or focus) a desktop UI element identified by its @snapshot:eN ref from desktop_snapshot. Set return_snapshot=true or return_screenshot=true to observe the updated window in the same turn.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "node": { "type": "string" },
                        "ref_id": { "type": "string", "description": "Element ref e.g. '@s8f3k2p9:e8'" },
                        "seq": { "type": "integer", "minimum": 1, "description": "Optional snapshot generation sequence number (Android: rejects stale_ref if screen drifted)" },
                        "kind": { "type": "string", "enum": ["click", "double_click", "right_click", "triple_click", "hover", "focus"], "default": "click", "description": "Pointer/focus action kind (default 'click')" },
                        "headed": { "type": "boolean", "default": false, "description": "Bring window to foreground before clicking" },
                        "return_snapshot": { "type": "boolean", "default": false, "description": "Wait briefly and return a fresh accessibility snapshot in the same call" },
                        "return_screenshot": { "type": "boolean", "default": false, "description": "Wait briefly and return a fresh window screenshot in the same call" },
                        "post_action_wait_ms": { "type": "integer", "default": 350, "minimum": 0, "maximum": 5000 },
                        "settle_ms": { "type": "integer", "default": 450, "minimum": 0, "maximum": 1500, "description": "Max settle window to verify UI effect after clicking (Android)" },
                        "skip_settle": { "type": "boolean", "default": false, "description": "Skip post-click UI settle verification for fastest dispatch" },
                        "max_edge": { "type": "integer", "default": 1280, "minimum": 240, "maximum": 4096 },
                        "jpeg_quality": { "type": "integer", "default": 72, "minimum": 20, "maximum": 95 },
                        "grid": { "type": "boolean", "default": false },
                        "crop": { "type": "array", "items": { "type": "integer", "minimum": 0, "maximum": 1000 }, "minItems": 4, "maxItems": 4 },
                        "include_base64": { "type": "boolean", "default": false },
                        "app": { "type": "string", "description": "Optional app name for post-action snapshot/screenshot" },
                        "window_id": { "type": "string", "description": "Optional window_id for post-action snapshot/screenshot" },
                        "timeout_ms": { "type": "integer" }
                    },
                    "required": ["ref_id"]
                }
            }),
            json!({
                "name": "desktop_type",
                "description": "Type text into a desktop UI element identified by its @snapshot:eN ref. Supports return_snapshot/return_screenshot for 1-turn action+observation.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "node": { "type": "string" },
                        "ref_id": { "type": "string" },
                        "text": { "type": "string" },
                        "verify_readback": { "type": "boolean", "default": true, "description": "Verify written value via live readback within 600ms (skipped for password fields)" },
                        "seq": { "type": "integer", "minimum": 1, "description": "Optional snapshot generation sequence number for ref_id (Android stale_ref guard)" },
                        "sensitive": { "type": "boolean", "default": false, "description": "Force in-memory secret redaction of typed text in logs and tool outputs (Android)" },
                        "headed": { "type": "boolean", "default": false, "description": "Bring window to foreground before typing" },
                        "return_snapshot": { "type": "boolean", "default": false },
                        "return_screenshot": { "type": "boolean", "default": false },
                        "post_action_wait_ms": { "type": "integer", "default": 350, "minimum": 0, "maximum": 5000 },
                        "max_edge": { "type": "integer", "default": 1280, "minimum": 240, "maximum": 4096 },
                        "jpeg_quality": { "type": "integer", "default": 72, "minimum": 20, "maximum": 95 },
                        "grid": { "type": "boolean", "default": false },
                        "crop": { "type": "array", "items": { "type": "integer", "minimum": 0, "maximum": 1000 }, "minItems": 4, "maxItems": 4 },
                        "include_base64": { "type": "boolean", "default": false },
                        "app": { "type": "string" },
                        "window_id": { "type": "string" },
                        "screen": { "type": "integer", "minimum": 0 },
                        "virtual_display": { "type": "boolean", "default": false },
                        "timeout_ms": { "type": "integer" }
                    },
                    "required": ["ref_id", "text"]
                }
            }),
            json!({
                "name": "desktop_press",
                "description": "Press a keyboard key or shortcut combo (e.g. 'Enter', 'Ctrl+S', 'Cmd+C') in a target desktop app/window. Pass headed=true with window_id/app to activate and focus the target window before sending keys.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "node": { "type": "string" },
                        "combo": { "type": "string" },
                        "app": { "type": "string" },
                        "window_id": { "type": "string" },
                        "screen": { "type": "integer", "minimum": 0 },
                        "virtual_display": { "type": "boolean", "default": false },
                        "headed": { "type": "boolean", "default": false, "description": "Activate and focus the target window before sending the key combo" },
                        "force": { "type": "boolean", "default": false },
                        "return_snapshot": { "type": "boolean", "default": false },
                        "return_screenshot": { "type": "boolean", "default": false },
                        "post_action_wait_ms": { "type": "integer", "default": 350, "minimum": 0, "maximum": 5000 },
                        "max_edge": { "type": "integer", "default": 1280, "minimum": 240, "maximum": 4096 },
                        "jpeg_quality": { "type": "integer", "default": 72, "minimum": 20, "maximum": 95 },
                        "grid": { "type": "boolean", "default": false },
                        "crop": { "type": "array", "items": { "type": "integer", "minimum": 0, "maximum": 1000 }, "minItems": 4, "maxItems": 4 },
                        "include_base64": { "type": "boolean", "default": false }
                    },
                    "required": ["combo"]
                }
            }),
            json!({
                "name": "desktop_screenshot",
                "description": "Capture a screenshot of a specific desktop window (by app or window_id) or display (by screen index) for visual fallback on Electron/Canvas/thin-tree apps. Returns a downscaled JPEG directly as MCP ImageContent plus window bounds, 0..1000 coordinate metadata, and change-gated frame_seq/changed/diff_score.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "node": { "type": "string" },
                        "app": { "type": "string", "description": "Target application name" },
                        "window_id": { "type": "string", "description": "Target window ID" },
                        "screen": { "type": "integer", "minimum": 0, "description": "Optional display index (cannot combine with app/window_id; Android: 1 uses VirtualDisplay)" },
                        "virtual_display": { "type": "boolean", "default": false, "description": "Capture virtual/secondary display (Windows VDD / secondary monitor or Android background VirtualDisplay)" },
                        "output_path": { "type": "string", "description": "Optional file path to save PNG instead of returning inline MCP ImageContent" },
                        "max_edge": { "type": "integer", "default": 1280, "minimum": 240, "maximum": 4096, "description": "Max long-edge resolution in pixels (use 480 for fast low-res preview)" },
                        "jpeg_quality": { "type": "integer", "default": 72, "minimum": 20, "maximum": 95, "description": "JPEG quality (20..95; use 35..45 for fast low-res preview)" },
                        "grid": { "type": "boolean", "default": false, "description": "Overlay a 0..1000 normalized coordinate grid with numeric labels onto the screenshot" },
                        "crop": { "type": "array", "items": { "type": "integer", "minimum": 0, "maximum": 1000 }, "minItems": 4, "maxItems": 4, "description": "Optional [x1, y1, x2, y2] normalized 0..1000 region to crop before resizing (ideal for CAPTCHA close-ups)" },
                        "include_base64": { "type": "boolean", "default": false, "description": "Embed compact JPEG image_base64 directly in JSON text output (for text-only MCP hosts that strip ImageContent)" }
                    }
                }
            }),
            json!({
                "name": "desktop_click_at",
                "description": "Visual coordinate fallback click using 0..1000 normalized coordinates relative to a target window (or display). Ideal when desktop_snapshot returns tree_status='thin' or 'empty' (Electron, QQ, Canvas, games).",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "node": { "type": "string" },
                        "x": { "type": "number", "minimum": 0, "maximum": 1000, "description": "Horizontal coordinate in 0..1000 grid relative to target window/display" },
                        "y": { "type": "number", "minimum": 0, "maximum": 1000, "description": "Vertical coordinate in 0..1000 grid relative to target window/display" },
                        "app": { "type": "string", "description": "Target application name" },
                        "window_id": { "type": "string", "description": "Target window ID" },
                        "screen": { "type": "integer", "minimum": 0, "description": "Display index if clicking on screen rather than a window" },
                        "virtual_display": { "type": "boolean", "default": false },
                        "button": { "type": "string", "enum": ["left", "right", "middle"], "default": "left" },
                        "count": { "type": "integer", "default": 1, "minimum": 1, "maximum": 3 },
                        "modifiers": { "type": "array", "items": { "type": "string", "enum": ["shift", "ctrl", "alt", "meta", "cmd"] } },
                        "headed": { "type": "boolean", "default": true, "description": "True (default): physical screen-absolute click after raising window. False: background window-relative click via window_id without stealing focus." },
                        "return_screenshot": { "type": "boolean", "default": false, "description": "Return updated window screenshot after clicking" },
                        "return_snapshot": { "type": "boolean", "default": false },
                        "post_action_wait_ms": { "type": "integer", "default": 500, "minimum": 0, "maximum": 5000 },
                        "settle_ms": { "type": "integer", "default": 450, "minimum": 0, "maximum": 1500, "description": "Max settle window to verify UI effect after clicking (Android)" },
                        "skip_settle": { "type": "boolean", "default": false, "description": "Skip post-click UI settle verification for fastest dispatch" },
                        "max_edge": { "type": "integer", "default": 1280, "minimum": 240, "maximum": 4096 },
                        "jpeg_quality": { "type": "integer", "default": 72, "minimum": 20, "maximum": 95 },
                        "grid": { "type": "boolean", "default": false },
                        "crop": { "type": "array", "items": { "type": "integer", "minimum": 0, "maximum": 1000 }, "minItems": 4, "maxItems": 4 },
                        "include_base64": { "type": "boolean", "default": false }
                    },
                    "required": ["x", "y"]
                }
            }),
            json!({
                "name": "desktop_scroll_at",
                "description": "Scroll at a 0..1000 normalized coordinate inside a target window or display.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "node": { "type": "string" },
                        "x": { "type": "number", "minimum": 0, "maximum": 1000 },
                        "y": { "type": "number", "minimum": 0, "maximum": 1000 },
                        "direction": { "type": "string", "enum": ["up", "down", "left", "right"], "default": "down" },
                        "amount": { "type": "integer", "default": 3, "minimum": 1, "maximum": 20 },
                        "mode": { "type": "string", "enum": ["normal", "held_drag"], "default": "normal", "description": "Android scroll mode: 'held_drag' breaks touchSlop and holds at endpoint to eliminate fling inertia" },
                        "hold_end_ms": { "type": "integer", "default": 220, "minimum": 150, "maximum": 500, "description": "Terminal stationary hold duration in ms for Android held_drag mode (zeros VelocityTracker)" },
                        "app": { "type": "string" },
                        "window_id": { "type": "string" },
                        "screen": { "type": "integer", "minimum": 0 },
                        "virtual_display": { "type": "boolean", "default": false },
                        "headed": { "type": "boolean", "default": true },
                        "return_screenshot": { "type": "boolean", "default": false },
                        "return_snapshot": { "type": "boolean", "default": false },
                        "post_action_wait_ms": { "type": "integer", "default": 400, "minimum": 0, "maximum": 5000 },
                        "max_edge": { "type": "integer", "default": 1280, "minimum": 240, "maximum": 4096 },
                        "jpeg_quality": { "type": "integer", "default": 72, "minimum": 20, "maximum": 95 },
                        "grid": { "type": "boolean", "default": false },
                        "crop": { "type": "array", "items": { "type": "integer", "minimum": 0, "maximum": 1000 }, "minItems": 4, "maxItems": 4 },
                        "include_base64": { "type": "boolean", "default": false }
                    },
                    "required": ["x", "y"]
                }
            }),
            json!({
                "name": "desktop_drag",
                "description": "Drag from a start element/0..1000 coordinate to an end element/0..1000 coordinate on a target window or display.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "node": { "type": "string" },
                        "from_ref": { "type": "string", "description": "Optional @snapshot:eN start ref" },
                        "from_x": { "type": "number", "minimum": 0, "maximum": 1000 },
                        "from_y": { "type": "number", "minimum": 0, "maximum": 1000 },
                        "to_ref": { "type": "string", "description": "Optional @snapshot:eN end ref" },
                        "to_x": { "type": "number", "minimum": 0, "maximum": 1000 },
                        "to_y": { "type": "number", "minimum": 0, "maximum": 1000 },
                        "app": { "type": "string" },
                        "window_id": { "type": "string" },
                        "screen": { "type": "integer", "minimum": 0 },
                        "virtual_display": { "type": "boolean", "default": false },
                        "duration_ms": { "type": "integer", "minimum": 50, "maximum": 5000 },
                        "mode": { "type": "string", "enum": ["normal", "held_drag"], "default": "normal", "description": "Android drag mode: 'held_drag' eliminates fling momentum via terminal hold heartbeats" },
                        "hold_end_ms": { "type": "integer", "default": 220, "minimum": 150, "maximum": 500, "description": "Terminal stationary hold duration in ms for Android held_drag mode" },
                        "headed": { "type": "boolean", "default": true },
                        "return_screenshot": { "type": "boolean", "default": false },
                        "return_snapshot": { "type": "boolean", "default": false },
                        "post_action_wait_ms": { "type": "integer", "default": 500, "minimum": 0, "maximum": 5000 },
                        "max_edge": { "type": "integer", "default": 1280, "minimum": 240, "maximum": 4096 },
                        "jpeg_quality": { "type": "integer", "default": 72, "minimum": 20, "maximum": 95 },
                        "grid": { "type": "boolean", "default": false },
                        "crop": { "type": "array", "items": { "type": "integer", "minimum": 0, "maximum": 1000 }, "minItems": 4, "maxItems": 4 },
                        "include_base64": { "type": "boolean", "default": false }
                    }
                }
            }),
            json!({
                "name": "desktop_input_paste",
                "description": "Clipboard-safe text input for CJK/IME, Electron, or custom-rendered fields where desktop_type fails. Optionally clicks (x,y) or ref_id first, backs up the current clipboard text, pastes via Ctrl+V/Cmd+V, optionally submits with Enter, and restores the original clipboard.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "node": { "type": "string" },
                        "text": { "type": "string", "description": "Text to paste into the focused input" },
                        "app": { "type": "string", "description": "Target application name" },
                        "window_id": { "type": "string", "description": "Target window ID" },
                        "screen": { "type": "integer", "minimum": 0 },
                        "virtual_display": { "type": "boolean", "default": false },
                        "ref_id": { "type": "string", "description": "Optional @snapshot:eN ref to click before pasting" },
                        "x": { "type": "number", "minimum": 0, "maximum": 1000, "description": "Optional 0..1000 x coordinate to click before pasting" },
                        "y": { "type": "number", "minimum": 0, "maximum": 1000, "description": "Optional 0..1000 y coordinate to click before pasting" },
                        "replace": { "type": "boolean", "default": false, "description": "Select all (Ctrl+A/Cmd+A) before pasting" },
                        "submit": { "type": "boolean", "default": false, "description": "Press Enter after pasting" },
                        "seq": { "type": "integer", "minimum": 1, "description": "Optional snapshot generation sequence number for ref_id (Android stale_ref guard)" },
                        "sensitive": { "type": "boolean", "default": false, "description": "Force in-memory secret redaction of pasted text in logs and tool outputs (Android)" },
                        "return_screenshot": { "type": "boolean", "default": false },
                        "return_snapshot": { "type": "boolean", "default": false },
                        "post_action_wait_ms": { "type": "integer", "default": 450, "minimum": 0, "maximum": 5000 },
                        "max_edge": { "type": "integer", "default": 1280, "minimum": 240, "maximum": 4096 },
                        "jpeg_quality": { "type": "integer", "default": 72, "minimum": 20, "maximum": 95 },
                        "grid": { "type": "boolean", "default": false },
                        "crop": { "type": "array", "items": { "type": "integer", "minimum": 0, "maximum": 1000 }, "minItems": 4, "maxItems": 4 },
                        "include_base64": { "type": "boolean", "default": false }
                    },
                    "required": ["text"]
                }
            }),
            json!({
                "name": "desktop_wait_for",
                "description": "Poll a target window's accessibility tree with exponential backoff until visible text appears (until_text), disappears (until_gone), or the window frame_hash changes (until_frame_changed). Faster and safer than blind fixed waits.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "node": { "type": "string" },
                        "app": { "type": "string", "description": "Target application name" },
                        "window_id": { "type": "string", "description": "Target window ID" },
                        "screen": { "type": "integer", "minimum": 0 },
                        "virtual_display": { "type": "boolean", "default": false },
                        "until_text": { "type": "string", "description": "Wait until this text appears in the accessibility tree (case-insensitive)" },
                        "until_gone": { "type": "string", "description": "Wait until this text disappears from the accessibility tree (case-insensitive)" },
                        "until_frame_changed": { "type": "string", "description": "Previous frame_hash; wait until the window tree hash differs" },
                        "timeout_ms": { "type": "integer", "default": 3000, "minimum": 100, "maximum": 15000 },
                        "max_depth": { "type": "integer", "default": 8, "minimum": 1, "maximum": 20 },
                        "return_snapshot": { "type": "boolean", "default": false, "description": "Include the matched snapshot in the response" }
                    }
                }
            }),
            json!({
                "name": "desktop_batch",
                "description": "Execute a deterministic sequence of up to 12 desktop actions, conditionals (if_text), bounded loops (repeat_until), extraction (extract), and inline assertions in a single MCP turn (open_app, focus_window, click, double_click, right_click, triple_click, hover, focus, click_text, click_at, drag, swipe, type, set_value, clear, select, check, uncheck, toggle, expand, collapse, scroll_to, input_paste, press, scroll_at, wait, expect_text, expect_gone, extract, repeat_until). Includes automatic stall/loop protection and dry_run=true validation.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "node": { "type": "string" },
                        "app": { "type": "string", "description": "Default app name inherited by steps" },
                        "window_id": { "type": "string", "description": "Default window_id inherited by steps" },
                        "screen": { "type": "integer", "minimum": 0, "description": "Default display index inherited by steps" },
                        "virtual_display": { "type": "boolean", "default": false, "description": "Default virtual_display flag inherited by steps (Windows VDD / secondary monitor or Android VirtualDisplay)" },
                        "headed": { "type": "boolean", "default": false },
                        "dry_run": { "type": "boolean", "default": false, "description": "Validate step syntax and target window without sending any real input" },
                        "disable_loop_guard": { "type": "boolean", "default": false, "description": "Disable automatic consecutive no-change / repeated-state loop halting" },
                        "steps": {
                            "type": "array",
                            "maxItems": 12,
                            "items": {
                                "type": "object",
                                "properties": {
                                    "action": { "type": "string", "enum": ["open_app", "focus_window", "click", "double_click", "right_click", "triple_click", "hover", "focus", "click_text", "click_at", "drag", "swipe", "type", "set_value", "clear", "select", "check", "uncheck", "toggle", "expand", "collapse", "scroll_to", "input_paste", "press", "scroll_at", "wait", "expect_text", "expect_gone", "extract", "repeat_until"] },
                                    "kind": { "type": "string", "enum": ["click", "double_click", "right_click", "triple_click", "hover", "focus"] },
                                    "value": { "type": "string" },
                                    "name": { "type": "string", "description": "Element name filter (for extract)" },
                                    "property": { "type": "string", "enum": ["text", "name", "value", "title", "description", "role", "ref_id", "row_text", "native_id", "bounds", "all"], "description": "Property to extract when action='extract' (default: 'text')" },
                                    "limit": { "type": "integer", "minimum": 1, "maximum": 100, "description": "Max matches to return when action='extract' (default: 20)" },
                                    "as": { "type": "string", "description": "Optional key name to store extracted values under batch-level 'extracted'" },
                                    "if_text": { "type": "string", "description": "Execute this step only if the current window tree contains this text (case-insensitive); otherwise skip" },
                                    "repeat_until": {
                                        "type": "object",
                                        "description": "Repeat this step (or inner 'steps' for action='repeat_until') until condition matches or max_attempts is reached",
                                        "properties": {
                                            "until_text": { "type": "string" },
                                            "until_gone": { "type": "string" },
                                            "until_frame_changed": { "oneOf": [{ "type": "boolean" }, { "type": "string" }] },
                                            "max_attempts": { "type": "integer", "minimum": 1, "maximum": 10, "default": 5 },
                                            "interval_ms": { "type": "integer", "minimum": 0, "maximum": 5000, "default": 200 }
                                        }
                                    },
                                    "steps": {
                                        "type": "array",
                                        "maxItems": 4,
                                        "description": "Inner sub-steps to repeat when action='repeat_until' (nested repeat_until is disallowed)"
                                    },
                                    "verify_readback": { "type": "boolean" },
                                    "app": { "type": "string", "description": "Step-level app name or package (for open_app / focus_window)" },
                                    "target": { "type": "string", "description": "Step-level target app, package, or URI (for open_app / focus_window)" },
                                    "near_text": { "type": "string", "description": "Row anchor text for click_text (locate and click target on the same row)" },
                                    "role": { "type": "string" },
                                    "native_id": { "type": "string" },
                                    "root_ref": { "type": "string" },
                                    "exact": { "type": "boolean" },
                                    "nth": { "type": "integer", "minimum": 0, "maximum": 20 },
                                    "optional": { "type": "boolean", "description": "If true on click_text, skip instead of failing when target is not found" },
                                    "ref_id": { "type": "string" },
                                    "text": { "type": "string" },
                                    "combo": { "type": "string" },
                                    "x": { "type": "number" },
                                    "y": { "type": "number" },
                                    "button": { "type": "string" },
                                    "count": { "type": "integer" },
                                    "direction": { "type": "string" },
                                    "amount": { "type": "integer" },
                                    "replace": { "type": "boolean" },
                                    "submit": { "type": "boolean" },
                                    "headed": { "type": "boolean" },
                                    "timeout_ms": { "type": "integer", "minimum": 100, "maximum": 15000 },
                                    "from_x": { "type": "number" },
                                    "from_y": { "type": "number" },
                                    "to_x": { "type": "number" },
                                    "to_y": { "type": "number" },
                                    "duration_ms": { "type": "integer", "minimum": 50, "maximum": 5000 },
                                    "ms": { "type": "integer", "minimum": 0, "maximum": 15000 },
                                    "settle_ms": { "type": "integer", "minimum": 0, "maximum": 1500 },
                                    "skip_settle": { "type": "boolean" },
                                    "screen": { "type": "integer", "minimum": 0 },
                                    "virtual_display": { "type": "boolean" },
                                    "mute_audio": { "type": "boolean" },
                                    "seq": { "type": "integer", "minimum": 1 },
                                    "mode": { "type": "string", "enum": ["normal", "held_drag"] },
                                    "hold_end_ms": { "type": "integer", "minimum": 150, "maximum": 500 },
                                    "sensitive": { "type": "boolean" }
                                },
                                "required": ["action"]
                            }
                        },
                        "return_snapshot": { "type": "boolean", "default": false },
                        "return_screenshot": { "type": "boolean", "default": false },
                        "post_action_wait_ms": { "type": "integer", "default": 350, "minimum": 0, "maximum": 5000 },
                        "settle_ms": { "type": "integer", "default": 450, "minimum": 0, "maximum": 1500, "description": "Default settle window inherited by click steps (Android)" },
                        "skip_settle": { "type": "boolean", "default": false, "description": "Default skip_settle inherited by click steps" },
                        "max_edge": { "type": "integer", "default": 1280, "minimum": 240, "maximum": 4096 },
                        "jpeg_quality": { "type": "integer", "default": 72, "minimum": 20, "maximum": 95 },
                        "grid": { "type": "boolean", "default": false },
                        "crop": { "type": "array", "items": { "type": "integer", "minimum": 0, "maximum": 1000 }, "minItems": 4, "maxItems": 4 },
                        "include_base64": { "type": "boolean", "default": false }
                    },
                    "required": ["steps"]
                }
            }),
            json!({
                "name": "desktop_list_windows",
                "description": "List accessible desktop windows with window IDs, app names, bounds, and titles.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "node": { "type": "string" },
                        "app": { "type": "string", "description": "Optional app name filter" }
                    }
                }
            }),
            json!({
                "name": "desktop_list_apps",
                "description": "List running desktop applications visible to the OS accessibility engine.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "node": { "type": "string" },
                        "app": { "type": "string", "description": "Optional app name filter" }
                    }
                }
            }),
            json!({
                "name": "desktop_focus_window",
                "description": "Bring a desktop application window to the foreground.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "node": { "type": "string" },
                        "app": { "type": "string" },
                        "window_id": { "type": "string" },
                        "title": { "type": "string" },
                        "screen": { "type": "integer", "minimum": 0 },
                        "virtual_display": { "type": "boolean", "default": false },
                        "mute_audio": { "type": "boolean", "default": true }
                    }
                }
            }),
            json!({
                "name": "desktop_close_app",
                "description": "Close a running desktop application (requires L2 human approval).",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "node": { "type": "string" },
                        "app": { "type": "string" },
                        "window_id": { "type": "string" },
                        "force": { "type": "boolean", "default": false },
                        "freeze": { "type": "boolean", "default": false, "description": "Android: use am freeze (fallback am set-inactive) instead of am force-stop" }
                    },
                    "required": ["app"]
                }
            }),
            json!({
                "name": "desktop_control",
                "description": "Read or manipulate a specific desktop UI control by @snapshot:eN ref: get (property: text/value/title/bounds/role/states), set_value (with 600ms readback verification), clear, select, check, uncheck, toggle, expand, collapse, or scroll_to.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "node": { "type": "string" },
                        "action": {
                            "type": "string",
                            "enum": ["get", "set_value", "clear", "select", "check", "uncheck", "toggle", "expand", "collapse", "scroll_to"]
                        },
                        "ref_id": { "type": "string", "description": "Element ref e.g. '@s8f3k2p9:e8'" },
                        "property": {
                            "type": "string",
                            "enum": ["text", "value", "title", "bounds", "role", "states"],
                            "default": "text",
                            "description": "Property to read when action='get'"
                        },
                        "value": { "type": "string", "description": "Value to set (for set_value) or option to choose (for select)" },
                        "verify_readback": { "type": "boolean", "default": true, "description": "Verify set_value via live readback within 600ms (skipped for password fields)" },
                        "headed": { "type": "boolean", "default": false },
                        "app": { "type": "string" },
                        "window_id": { "type": "string" },
                        "timeout_ms": { "type": "integer" },
                        "return_snapshot": { "type": "boolean", "default": false },
                        "return_screenshot": { "type": "boolean", "default": false },
                        "post_action_wait_ms": { "type": "integer", "default": 350, "minimum": 0, "maximum": 5000 },
                        "max_edge": { "type": "integer", "default": 1280, "minimum": 240, "maximum": 4096 },
                        "jpeg_quality": { "type": "integer", "default": 72, "minimum": 20, "maximum": 95 },
                        "grid": { "type": "boolean", "default": false },
                        "crop": { "type": "array", "items": { "type": "integer", "minimum": 0, "maximum": 1000 }, "minItems": 4, "maxItems": 4 },
                        "include_base64": { "type": "boolean", "default": false }
                    },
                    "required": ["action", "ref_id"]
                }
            }),
            json!({
                "name": "desktop_window",
                "description": "Manage desktop windows, displays, surfaces, and Windows virtual display drivers (VDD): minimize, maximize, restore, move (x,y), resize (width,height), move_to_display, list_displays, list_surfaces, vdd_status, vdd_enable, or vdd_disable.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "node": { "type": "string" },
                        "action": {
                            "type": "string",
                            "enum": ["minimize", "maximize", "restore", "move", "resize", "move_to_display", "list_displays", "list_surfaces", "vdd_status", "vdd_enable", "vdd_disable"]
                        },
                        "app": { "type": "string" },
                        "window_id": { "type": "string" },
                        "x": { "type": "number", "description": "Target x coordinate for action='move'" },
                        "y": { "type": "number", "description": "Target y coordinate for action='move'" },
                        "width": { "type": "number", "description": "Target width for action='resize'" },
                        "height": { "type": "number", "description": "Target height for action='resize'" },
                        "screen": { "type": "integer", "minimum": 0, "description": "Target display index for action='move_to_display'" },
                        "virtual_display": { "type": "boolean", "default": false, "description": "Auto-select virtual/secondary display for action='move_to_display'" },
                        "maximize": { "type": "boolean", "default": false, "description": "Maximize window after moving to target display (for action='move_to_display')" },
                        "device_id": { "type": "string", "description": "Optional Windows PnP InstanceId for action='vdd_enable' or 'vdd_disable'" },
                        "headed": { "type": "boolean", "default": false, "description": "Allow foreground/focus interaction policy" },
                        "return_snapshot": { "type": "boolean", "default": false },
                        "return_screenshot": { "type": "boolean", "default": false },
                        "post_action_wait_ms": { "type": "integer", "default": 300, "minimum": 0, "maximum": 5000 },
                        "max_edge": { "type": "integer", "default": 1280, "minimum": 240, "maximum": 4096 },
                        "jpeg_quality": { "type": "integer", "default": 72, "minimum": 20, "maximum": 95 },
                        "grid": { "type": "boolean", "default": false },
                        "crop": { "type": "array", "items": { "type": "integer", "minimum": 0, "maximum": 1000 }, "minItems": 4, "maxItems": 4 },
                        "include_base64": { "type": "boolean", "default": false }
                    },
                    "required": ["action"]
                }
            }),
            json!({
                "name": "desktop_notifications",
                "description": "List, invoke actions on, or dismiss OS desktop notifications: list, action, dismiss, dismiss_all.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "node": { "type": "string" },
                        "action": {
                            "type": "string",
                            "enum": ["list", "action", "dismiss", "dismiss_all"]
                        },
                        "app": { "type": "string", "description": "Optional app filter (for list / dismiss / dismiss_all)" },
                        "package_name": { "type": "string", "description": "Optional Android package name filter (alias for app)" },
                        "text": { "type": "string", "description": "Optional text filter (for list)" },
                        "since_ms": { "type": "integer", "minimum": 0, "description": "Optional epoch ms lower bound for notification timestamp (Android)" },
                        "limit": { "type": "integer", "minimum": 1, "maximum": 100, "description": "Optional limit (for list)" },
                        "privacy_mode": { "type": "boolean", "description": "Mask sensitive OTP/payment notification text when true (Android)" },
                        "active_only": { "type": "boolean", "description": "Return only currently active shade notifications (Android)" },
                        "key": { "type": "string", "description": "Optional Android notification key for action='dismiss'" },
                        "index": { "type": "integer", "minimum": 0, "description": "0-based notification index (for action / dismiss)" },
                        "action_name": { "type": "string", "description": "Notification button/action label (for action='action')" },
                        "expected_app": { "type": "string", "description": "Identity guard: expected app name for action/dismiss" },
                        "expected_title": { "type": "string", "description": "Identity guard: expected notification title for action/dismiss" },
                        "headed": { "type": "boolean", "description": "Allow foreground/focus steal when interacting with notifications (default false for list, true for mutations)" }
                    },
                    "required": ["action"]
                }
            }),
        ]
    }
    #[cfg(not(feature = "embedded"))]
    {
        Vec::new()
    }
}

pub fn is_desktop_tool(name: &str) -> bool {
    matches!(
        name,
        "desktop_snapshot"
            | "desktop_find"
            | "desktop_click"
            | "desktop_type"
            | "desktop_press"
            | "desktop_screenshot"
            | "desktop_click_at"
            | "desktop_scroll_at"
            | "desktop_drag"
            | "desktop_input_paste"
            | "desktop_wait_for"
            | "desktop_batch"
            | "desktop_list_windows"
            | "desktop_list_apps"
            | "desktop_focus_window"
            | "desktop_close_app"
            | "desktop_control"
            | "desktop_window"
            | "desktop_notifications"
    )
}

pub async fn exec_desktop_tool(tool: &str, args: &Value) -> Result<String> {
    #[cfg(feature = "embedded")]
    {
        let tool_owned = tool.to_string();
        let args_owned = args.clone();
        tokio::task::spawn_blocking(move || exec_embedded_sync(&tool_owned, &args_owned))
            .await
            .map_err(|e| anyhow::anyhow!("Desktop task panicked: {}", e))?
    }
    #[cfg(not(feature = "embedded"))]
    {
        let _ = args;
        bail!(
            "Tool '{}' requires PraxLink embedded-desktop feature.",
            tool
        )
    }
}

/// Map a 0..1000 normalized coordinate pair onto a bounding box `(x, y, width, height)`.
pub fn map_normalized_point(
    origin_x: f64,
    origin_y: f64,
    width: f64,
    height: f64,
    nx: f64,
    ny: f64,
) -> (f64, f64) {
    let cx = nx.clamp(0.0, 1000.0) / 1000.0;
    let cy = ny.clamp(0.0, 1000.0) / 1000.0;
    (origin_x + width * cx, origin_y + height * cy)
}

/// Count addressable `@...:eN` element references inside a snapshot JSON payload.
pub fn count_snapshot_refs(val: &Value) -> usize {
    fn walk(v: &Value, count: &mut usize) {
        match v {
            Value::Object(map) => {
                for child in map.values() {
                    walk(child, count);
                }
            }
            Value::Array(arr) => {
                for item in arr {
                    walk(item, count);
                }
            }
            Value::String(s) => {
                // Also count text-formatted `@sXXXX:eN` tokens in compact tree strings.
                let bytes = s.as_bytes();
                let mut i = 0;
                while i + 3 < bytes.len() {
                    if bytes[i] == b'@' {
                        if let Some(colon_off) = s[i + 1..].find(":e") {
                            if colon_off > 0 && colon_off <= 16 {
                                *count += 1;
                                i += colon_off + 3;
                                continue;
                            }
                        }
                    }
                    i += 1;
                }
            }
            _ => {}
        }
    }
    let mut n = 0;
    walk(val, &mut n);
    n
}

/// Strip ephemeral `@<snapshot_id>:` prefixes so identical UI trees hash identically across snapshots.
fn normalize_ref_string(s: &str) -> String {
    if let Some(rest) = s.strip_prefix('@') {
        if let Some(idx) = rest.find(":e") {
            return format!("@:{}", &rest[idx + 1..]);
        }
    }
    s.to_string()
}


/// Heuristic denoiser for dynamic clock / countdown / cursor text so Settle frame_hash
/// does not false-trigger on ticking timers.
fn is_volatile_ui_text(raw: &str) -> bool {
    let t = raw.trim();
    if t.is_empty() {
        return false;
    }
    if matches!(t, "|" | "/" | "-" | "\\" | "…" | "..." | "●" | "○") {
        return true;
    }
    // Pure HH:MM:SS or MM:SS countdown / clock
    let parts: Vec<&str> = t.split(':').collect();
    if (parts.len() == 2 || parts.len() == 3)
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.len() <= 2 && p.bytes().all(|b| b.is_ascii_digit()))
    {
        return true;
    }
    false
}

fn is_row_container_role(role: &str) -> bool {
    let r = role.to_ascii_lowercase();
    matches!(
        r.as_str(),
        "listitem"
            | "list_item"
            | "row"
            | "tablerow"
            | "table_row"
            | "treeitem"
            | "tree_item"
            | "dataitem"
            | "data_item"
            | "menuitem"
            | "menu_item"
            | "cell"
    )
}

fn collect_row_summary(v: &Value, texts: &mut Vec<String>, actions: &mut Vec<Value>, budget: &mut usize) {
    if *budget == 0 {
        return;
    }
    *budget -= 1;
    match v {
        Value::Array(arr) => {
            for item in arr {
                collect_row_summary(item, texts, actions, budget);
            }
        }
        Value::Object(map) => {
            let label = map
                .get("name")
                .or_else(|| map.get("text"))
                .or_else(|| map.get("title"))
                .and_then(|x| x.as_str())
                .map(str::trim)
                .unwrap_or("");
            if !label.is_empty() && !texts.iter().any(|t| t == label) {
                texts.push(label.to_string());
            }
            if let Some(ref_id) = map.get("ref_id").or_else(|| map.get("ref")).and_then(|x| x.as_str()) {
                if actions.len() < 4 {
                    let role = map.get("role").and_then(|x| x.as_str()).unwrap_or("");
                    actions.push(json!({
                        "ref_id": ref_id,
                        "name": label,
                        "role": role,
                    }));
                }
            }
            if let Some(children) = map.get("children") {
                collect_row_summary(children, texts, actions, budget);
            }
        }
        _ => {}
    }
}

fn attach_row_ctx_recursive(v: &mut Value, row_text: &str, nearby: &[Value]) {
    match v {
        Value::Array(arr) => {
            for item in arr {
                attach_row_ctx_recursive(item, row_text, nearby);
            }
        }
        Value::Object(map) => {
            let has_ref = map.contains_key("ref_id") || map.contains_key("ref");
            if has_ref {
                if !row_text.is_empty() && !map.contains_key("row_text") {
                    map.insert("row_text".into(), json!(row_text));
                }
                let self_ref = map
                    .get("ref_id")
                    .or_else(|| map.get("ref"))
                    .and_then(|x| x.as_str())
                    .unwrap_or("");
                let others: Vec<Value> = nearby
                    .iter()
                    .filter(|a| a.get("ref_id").and_then(|x| x.as_str()) != Some(self_ref))
                    .cloned()
                    .collect();
                if !others.is_empty() && !map.contains_key("nearby_actions") {
                    map.insert("nearby_actions".into(), Value::Array(others));
                }
            }
            if let Some(children) = map.get_mut("children") {
                attach_row_ctx_recursive(children, row_text, nearby);
            }
        }
        _ => {}
    }
}

/// Enrich interactive nodes inside row-like containers with `row_text` (<=120 chars)
/// and `nearby_actions` (up to 4 sibling refs), matching Android's structured a11y context.
pub fn enrich_row_context(val: &mut Value) {
    fn walk(v: &mut Value) {
        match v {
            Value::Array(arr) => {
                for item in arr {
                    walk(item);
                }
            }
            Value::Object(map) => {
                let is_row = map
                    .get("role")
                    .and_then(|r| r.as_str())
                    .map(is_row_container_role)
                    .unwrap_or(false);
                if is_row {
                    let mut texts = Vec::new();
                    let mut actions = Vec::new();
                    let mut budget = 32usize;
                    if let Some(children) = map.get("children") {
                        collect_row_summary(children, &mut texts, &mut actions, &mut budget);
                    }
                    let joined: String = texts.join(" · ").chars().take(120).collect();
                    if !joined.is_empty() || !actions.is_empty() {
                        if let Some(children) = map.get_mut("children") {
                            attach_row_ctx_recursive(children, &joined, &actions);
                        }
                    }
                    return;
                }
                if let Some(children) = map.get_mut("children") {
                    walk(children);
                }
            }
            _ => {}
        }
    }
    if let Some(tree) = val.get_mut("tree") {
        walk(tree);
    } else {
        walk(val);
    }
}

fn find_row_context_map(val: &Value) -> std::collections::HashMap<String, (String, Value)> {
    let mut out = std::collections::HashMap::new();
    fn walk(v: &Value, out: &mut std::collections::HashMap<String, (String, Value)>) {
        match v {
            Value::Array(arr) => {
                for item in arr {
                    walk(item, out);
                }
            }
            Value::Object(map) => {
                if let Some(ref_id) = map.get("ref_id").or_else(|| map.get("ref")).and_then(|x| x.as_str()) {
                    let rt = map
                        .get("row_text")
                        .and_then(|x| x.as_str())
                        .unwrap_or("")
                        .to_string();
                    let na = map
                        .get("nearby_actions")
                        .cloned()
                        .unwrap_or(Value::Null);
                    if !rt.is_empty() || !na.is_null() {
                        out.insert(ref_id.to_string(), (rt, na));
                    }
                }
                if let Some(children) = map.get("children") {
                    walk(children, out);
                }
            }
            _ => {}
        }
    }
    let target = val.get("tree").unwrap_or(val);
    walk(target, &mut out);
    out
}

/// Compute a deterministic 64-bit FNV-1a frame hash over a snapshot's accessibility tree (ignoring ephemeral snapshot IDs).
pub fn compute_frame_hash(val: &Value) -> String {
    const FNV_OFFSET: u64 = 0xcbf29ce484222325;
    const FNV_PRIME: u64 = 0x00000100000001B3;

    fn mix(h: &mut u64, bytes: &[u8]) {
        for &b in bytes {
            *h ^= b as u64;
            *h = h.wrapping_mul(FNV_PRIME);
        }
        *h ^= 0xff;
        *h = h.wrapping_mul(FNV_PRIME);
    }

    fn walk(v: &Value, h: &mut u64) {
        match v {
            Value::Null => mix(h, b"null"),
            Value::Bool(b) => mix(h, if *b { b"true" } else { b"false" }),
            Value::Number(n) => mix(h, n.to_string().as_bytes()),
            Value::String(s) => {
                if !is_volatile_ui_text(s) {
                    let norm = normalize_ref_string(s);
                    mix(h, norm.as_bytes());
                }
            }
            Value::Array(arr) => {
                mix(h, b"[");
                for item in arr {
                    walk(item, h);
                }
                mix(h, b"]");
            }
            Value::Object(map) => {
                mix(h, b"{");
                let mut keys: Vec<&String> = map
                    .keys()
                    .filter(|k| k.as_str() != "snapshot_id" && k.as_str() != "frame_hash")
                    .collect();
                keys.sort();
                for k in keys {
                    mix(h, k.as_bytes());
                    walk(&map[k], h);
                }
                mix(h, b"}");
            }
        }
    }

    let mut h = FNV_OFFSET;
    let target = val.get("tree").unwrap_or(val);
    walk(target, &mut h);
    format!("{:016x}", h)
}

/// Case-insensitive substring search across all user-visible text fields in a snapshot tree.
pub fn tree_contains_text(val: &Value, needle: &str) -> bool {
    let needle_lower = needle.to_lowercase();
    if needle_lower.is_empty() {
        return true;
    }
    fn walk(v: &Value, needle_lower: &str) -> bool {
        match v {
            Value::String(s) => s.to_lowercase().contains(needle_lower),
            Value::Array(arr) => arr.iter().any(|x| walk(x, needle_lower)),
            Value::Object(map) => map.iter().any(|(k, child)| {
                if matches!(k.as_str(), "snapshot_id" | "ref_id" | "ref" | "frame_hash") {
                    return false;
                }
                walk(child, needle_lower)
            }),
            _ => false,
        }
    }
    let target = val.get("tree").unwrap_or(val);
    walk(target, &needle_lower)
}

/// Parse and clamp optional `text_limit` and `max_tree_nodes` snapshot controls.
pub fn parse_snapshot_limits(args: &Value) -> (usize, usize) {
    let text_limit = args
        .get("text_limit")
        .and_then(|v| v.as_u64())
        .map(|n| n as usize)
        .unwrap_or(DEFAULT_SNAPSHOT_TEXT_LIMIT)
        .clamp(MIN_SNAPSHOT_TEXT_LIMIT, MAX_SNAPSHOT_TEXT_LIMIT);
    let max_tree_nodes = args
        .get("max_tree_nodes")
        .and_then(|v| v.as_u64())
        .map(|n| n as usize)
        .unwrap_or(DEFAULT_SNAPSHOT_MAX_TREE_NODES)
        .clamp(MIN_SNAPSHOT_MAX_TREE_NODES, MAX_SNAPSHOT_MAX_TREE_NODES);
    (text_limit, max_tree_nodes)
}

fn truncate_chars(s: &str, max_chars: usize) -> (String, bool) {
    if max_chars == 0 {
        return (String::new(), !s.is_empty());
    }
    let count = s.chars().count();
    if count <= max_chars {
        return (s.to_string(), false);
    }
    let mut out: String = s.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    (out, true)
}

fn count_json_nodes(v: &Value) -> usize {
    match v {
        Value::Object(map) => {
            1 + map
                .get("children")
                .map(count_json_nodes)
                .unwrap_or(0)
        }
        Value::Array(arr) => arr.iter().map(count_json_nodes).sum(),
        _ => 0,
    }
}

/// Apply per-field text length and total tree node caps in-place to protect context and memory.
pub fn apply_snapshot_limits(val: &mut Value, text_limit: usize, max_tree_nodes: usize) {
    let eff_text = text_limit.clamp(MIN_SNAPSHOT_TEXT_LIMIT, MAX_SNAPSHOT_TEXT_LIMIT);
    let eff_nodes = max_tree_nodes.clamp(MIN_SNAPSHOT_MAX_TREE_NODES, MAX_SNAPSHOT_MAX_TREE_NODES);

    struct Limiter {
        text_limit: usize,
        max_nodes: usize,
        kept_nodes: usize,
        omitted_nodes: usize,
        text_truncated_fields: usize,
    }

    impl Limiter {
        fn walk_node(&mut self, v: &mut Value) -> bool {
            match v {
                Value::Object(map) => {
                    if self.kept_nodes >= self.max_nodes {
                        self.omitted_nodes += count_json_nodes(&Value::Object(std::mem::take(map)));
                        return false;
                    }
                    self.kept_nodes += 1;
                    for key in ["name", "text", "title", "value", "description", "row_text"] {
                        if let Some(Value::String(s)) = map.get_mut(key) {
                            let (clipped, was_clipped) = truncate_chars(s, self.text_limit);
                            if was_clipped {
                                *s = clipped;
                                self.text_truncated_fields += 1;
                            }
                        }
                    }
                    if let Some(Value::Array(children)) = map.get_mut("children") {
                        let mut kept_children = Vec::with_capacity(children.len());
                        for mut child in std::mem::take(children) {
                            if self.walk_node(&mut child) {
                                kept_children.push(child);
                            }
                        }
                        *children = kept_children;
                    }
                    true
                }
                Value::Array(arr) => {
                    let mut kept = Vec::with_capacity(arr.len());
                    for mut item in std::mem::take(arr) {
                        if self.walk_node(&mut item) {
                            kept.push(item);
                        }
                    }
                    *arr = kept;
                    true
                }
                Value::String(s) => {
                    let lines: Vec<&str> = s.lines().collect();
                    let total_lines = lines.len();
                    let mut kept_lines = Vec::with_capacity(total_lines.min(self.max_nodes));
                    for line in lines.iter().take(self.max_nodes) {
                        let (clipped, was_clipped) = truncate_chars(line, self.text_limit);
                        if was_clipped {
                            self.text_truncated_fields += 1;
                        }
                        kept_lines.push(clipped);
                    }
                    if total_lines > self.max_nodes {
                        self.omitted_nodes += total_lines - self.max_nodes;
                    }
                    self.kept_nodes += kept_lines.len();
                    *s = kept_lines.join("\n");
                    true
                }
                _ => true,
            }
        }
    }

    let mut limiter = Limiter {
        text_limit: eff_text,
        max_nodes: eff_nodes,
        kept_nodes: 0,
        omitted_nodes: 0,
        text_truncated_fields: 0,
    };

    if let Some(obj) = val.as_object_mut() {
        if let Some(tree) = obj.get_mut("tree") {
            let _ = limiter.walk_node(tree);
        }
        if let Some(elements) = obj.get_mut("elements") {
            let _ = limiter.walk_node(elements);
        }
        let truncated = limiter.omitted_nodes > 0 || limiter.text_truncated_fields > 0;
        obj.insert("truncated".into(), json!(truncated));
        obj.insert(
            "limits".into(),
            json!({
                "text_limit": eff_text,
                "max_tree_nodes": eff_nodes
            }),
        );
        if truncated {
            obj.insert("returned_nodes".into(), json!(limiter.kept_nodes));
            if limiter.omitted_nodes > 0 {
                obj.insert("omitted_nodes".into(), json!(limiter.omitted_nodes));
            }
            if limiter.text_truncated_fields > 0 {
                obj.insert(
                    "text_truncated_fields".into(),
                    json!(limiter.text_truncated_fields),
                );
            }
        }
    }
}

fn is_valid_extract_property(prop: &str) -> bool {
    matches!(
        prop,
        "text"
            | "name"
            | "value"
            | "title"
            | "description"
            | "role"
            | "ref_id"
            | "row_text"
            | "native_id"
            | "bounds"
            | "all"
    )
}

fn validate_repeat_until_spec(spec: &Value, idx: usize) -> Result<()> {
    let obj = spec
        .as_object()
        .with_context(|| format!("step[{}] 'repeat_until' must be an object", idx))?;
    let has_text = obj
        .get("until_text")
        .and_then(|v| v.as_str())
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false);
    let has_gone = obj
        .get("until_gone")
        .and_then(|v| v.as_str())
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false);
    let has_frame = match obj.get("until_frame_changed") {
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => !s.trim().is_empty(),
        _ => false,
    };
    if !has_text && !has_gone && !has_frame {
        bail!(
            "step[{}] 'repeat_until' requires at least one of 'until_text', 'until_gone', or 'until_frame_changed'",
            idx
        );
    }
    if let Some(ma) = obj.get("max_attempts") {
        let n = ma
            .as_u64()
            .with_context(|| format!("step[{}] 'repeat_until.max_attempts' must be a positive integer", idx))?;
        if n == 0 || n as usize > HARD_MAX_REPEAT_ATTEMPTS {
            bail!(
                "step[{}] 'repeat_until.max_attempts' must be between 1 and {} (got {})",
                idx,
                HARD_MAX_REPEAT_ATTEMPTS,
                n
            );
        }
    }
    if let Some(iv) = obj.get("interval_ms") {
        let n = iv
            .as_u64()
            .with_context(|| format!("step[{}] 'repeat_until.interval_ms' must be a non-negative integer", idx))?;
        if n > MAX_REPEAT_INTERVAL_MS {
            bail!(
                "step[{}] 'repeat_until.interval_ms' must be <= {} (got {})",
                idx,
                MAX_REPEAT_INTERVAL_MS,
                n
            );
        }
    }
    Ok(())
}

/// Validate a single `desktop_batch` step (used by both `dry_run` and execution).
pub fn validate_batch_step(step: &Value, idx: usize, allow_repeat_action: bool) -> Result<Value> {
    let action = step
        .get("action")
        .and_then(|v| v.as_str())
        .with_context(|| format!("step[{}] missing 'action'", idx))?;

    if let Some(cond) = step.get("if_text") {
        if !cond.is_null() {
            let s = cond
                .as_str()
                .with_context(|| format!("step[{}] 'if_text' must be a string", idx))?;
            if s.trim().is_empty() {
                bail!("step[{}] 'if_text' must not be empty", idx);
            }
        }
    }

    if let Some(alias) = step.get("as") {
        if !alias.is_null() {
            let s = alias
                .as_str()
                .with_context(|| format!("step[{}] 'as' must be a string", idx))?;
            if s.trim().is_empty() {
                bail!("step[{}] 'as' must not be empty", idx);
            }
        }
    }

    let has_repeat_spec = step.get("repeat_until").is_some_and(|v| !v.is_null());
    if !allow_repeat_action && (action == "repeat_until" || has_repeat_spec) {
        bail!("step[{}] nested 'repeat_until' is not allowed", idx);
    }
    if has_repeat_spec {
        if let Some(spec) = step.get("repeat_until") {
            validate_repeat_until_spec(spec, idx)?;
        }
    }

    let mut preview = json!({ "index": idx, "action": action, "valid": true });
    if let Some(cond) = step.get("if_text").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()) {
        preview["if_text"] = json!(cond);
    }
    if has_repeat_spec {
        preview["repeat_until"] = json!(true);
    }
    if let Some(alias) = step.get("as").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()) {
        preview["extract_as"] = json!(alias);
    }

    match action {
        "open_app" | "focus_window" | "wait" => {}
        "click_text" => {
            let has_t = step
                .get("text")
                .and_then(|v| v.as_str())
                .map(|x| !x.trim().is_empty())
                .unwrap_or(false);
            let has_n = step
                .get("near_text")
                .and_then(|v| v.as_str())
                .map(|x| !x.trim().is_empty())
                .unwrap_or(false);
            if !has_t && !has_n {
                bail!("step[{}] 'click_text' requires 'text' or 'near_text'", idx);
            }
        }
        "click" | "double_click" | "right_click" | "triple_click" | "hover" | "focus"
        | "clear" | "check" | "uncheck" | "toggle" | "expand" | "collapse" | "scroll_to" => {
            step.get("ref_id")
                .and_then(|v| v.as_str())
                .with_context(|| format!("step[{}] '{}' requires 'ref_id'", idx, action))?;
        }
        "set_value" | "select" => {
            step.get("ref_id")
                .and_then(|v| v.as_str())
                .with_context(|| format!("step[{}] '{}' requires 'ref_id'", idx, action))?;
            step.get("value")
                .or_else(|| step.get("text"))
                .and_then(|v| v.as_str())
                .with_context(|| {
                    format!("step[{}] '{}' requires 'value' (or 'text')", idx, action)
                })?;
        }
        "click_at" | "scroll_at" => {
            step.get("x")
                .and_then(|v| v.as_f64())
                .with_context(|| format!("step[{}] '{}' requires numeric 'x'", idx, action))?;
            step.get("y")
                .and_then(|v| v.as_f64())
                .with_context(|| format!("step[{}] '{}' requires numeric 'y'", idx, action))?;
        }
        "type" => {
            step.get("ref_id")
                .and_then(|v| v.as_str())
                .with_context(|| format!("step[{}] 'type' requires 'ref_id'", idx))?;
            step.get("text")
                .and_then(|v| v.as_str())
                .with_context(|| format!("step[{}] 'type' requires 'text'", idx))?;
        }
        "input_paste" | "expect_text" | "expect_gone" => {
            step.get("text")
                .and_then(|v| v.as_str())
                .with_context(|| format!("step[{}] '{}' requires 'text'", idx, action))?;
        }
        "press" => {
            step.get("combo")
                .and_then(|v| v.as_str())
                .with_context(|| format!("step[{}] 'press' requires 'combo'", idx))?;
        }
        "extract" => {
            if let Some(prop) = step.get("property").and_then(|v| v.as_str()) {
                if !is_valid_extract_property(prop) {
                    bail!(
                        "step[{}] unsupported extract property '{}' (expected text|name|value|title|description|role|ref_id|row_text|native_id|bounds|all)",
                        idx,
                        prop
                    );
                }
            } else if step.get("property").is_some_and(|v| !v.is_null()) {
                bail!("step[{}] 'extract.property' must be a string", idx);
            }
            if let Some(lim) = step.get("limit") {
                let n = lim
                    .as_u64()
                    .with_context(|| format!("step[{}] 'extract.limit' must be a positive integer", idx))?;
                if n == 0 || n > 100 {
                    bail!(
                        "step[{}] 'extract.limit' must be between 1 and 100 (got {})",
                        idx,
                        n
                    );
                }
            }
        }
        "repeat_until" => {
            if !has_repeat_spec {
                bail!("step[{}] action 'repeat_until' requires a 'repeat_until' condition object", idx);
            }
            let sub_steps = step
                .get("steps")
                .and_then(|v| v.as_array())
                .with_context(|| format!("step[{}] action 'repeat_until' requires 'steps' array", idx))?;
            if sub_steps.is_empty() {
                bail!("step[{}] 'repeat_until.steps' must not be empty", idx);
            }
            if sub_steps.len() > MAX_REPEAT_SUBSTEPS {
                bail!(
                    "step[{}] 'repeat_until.steps' supports at most {} sub-steps (got {})",
                    idx,
                    MAX_REPEAT_SUBSTEPS,
                    sub_steps.len()
                );
            }
            let mut sub_preview = Vec::with_capacity(sub_steps.len());
            for (si, sub) in sub_steps.iter().enumerate() {
                sub_preview.push(validate_batch_step(sub, si, false)?);
            }
            preview["sub_steps"] = Value::Array(sub_preview);
        }
        other => bail!("step[{}] unsupported batch action '{}'", idx, other),
    }

    Ok(preview)
}

fn repeat_condition_met(spec: &Value, snap: &Value, initial_hash: Option<&str>) -> bool {
    let cur_hash = snap
        .get("frame_hash")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let text_ok = spec
        .get("until_text")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .is_none_or(|t| tree_contains_text(snap, t));
    let gone_ok = spec
        .get("until_gone")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .is_none_or(|t| !tree_contains_text(snap, t));
    let frame_ok = match spec.get("until_frame_changed") {
        Some(Value::Bool(true)) => initial_hash.is_some_and(|prev| !cur_hash.is_empty() && cur_hash != prev),
        Some(Value::String(prev)) if !prev.trim().is_empty() => !cur_hash.is_empty() && cur_hash != prev.trim(),
        _ => true,
    };
    text_ok && gone_ok && frame_ok
}

fn field_matches(candidate: Option<&str>, needle: &str, exact: bool) -> bool {
    let Some(raw) = candidate else {
        return false;
    };
    if exact {
        raw.trim().eq_ignore_ascii_case(needle)
    } else {
        raw.to_lowercase().contains(&needle.to_lowercase())
    }
}

/// Extract structured element text/properties from a snapshot tree according to `spec`.
pub fn extract_from_snapshot(snap: &Value, spec: &Value) -> Result<Value> {
    let prop = spec
        .get("property")
        .and_then(|v| v.as_str())
        .unwrap_or("text");
    if !is_valid_extract_property(prop) {
        bail!("Unsupported extract property '{}'", prop);
    }
    let exact = spec.get("exact").and_then(|v| v.as_bool()).unwrap_or(false);
    let limit = spec
        .get("limit")
        .and_then(|v| v.as_u64())
        .unwrap_or(20)
        .clamp(1, 100) as usize;

    let role_filter = spec.get("role").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty());
    let text_filter = spec.get("text").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty());
    let name_filter = spec.get("name").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty());
    let value_filter = spec.get("value").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty());
    let native_id_filter = spec.get("native_id").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty());

    let mut matches = Vec::new();
    let mut values = Vec::new();

    #[allow(clippy::too_many_arguments)]
    fn walk(
        v: &Value,
        prop: &str,
        exact: bool,
        limit: usize,
        role_filter: Option<&str>,
        text_filter: Option<&str>,
        name_filter: Option<&str>,
        value_filter: Option<&str>,
        native_id_filter: Option<&str>,
        matches: &mut Vec<Value>,
        values: &mut Vec<Value>,
    ) {
        if matches.len() >= limit {
            return;
        }
        match v {
            Value::Array(arr) => {
                for item in arr {
                    walk(
                        item,
                        prop,
                        exact,
                        limit,
                        role_filter,
                        text_filter,
                        name_filter,
                        value_filter,
                        native_id_filter,
                        matches,
                        values,
                    );
                    if matches.len() >= limit {
                        break;
                    }
                }
            }
            Value::Object(map) => {
                let is_pw = guard::node_is_password(map);
                let role_str = map.get("role").and_then(|x| x.as_str());
                let name_str = map
                    .get("name")
                    .or_else(|| map.get("title"))
                    .and_then(|x| x.as_str());
                let text_str = map.get("text").and_then(|x| x.as_str());
                let desc_str = map.get("description").and_then(|x| x.as_str());
                let val_str = map.get("value").and_then(|x| x.as_str());
                let nid_str = map.get("native_id").and_then(|x| x.as_str());

                let role_ok = role_filter.is_none_or(|f| field_matches(role_str, f, exact));
                let name_ok = name_filter.is_none_or(|f| {
                    field_matches(name_str, f, exact) || field_matches(text_str, f, exact)
                });
                let value_ok = value_filter.is_none_or(|f| {
                    !is_pw && field_matches(val_str, f, exact)
                });
                let nid_ok = native_id_filter.is_none_or(|f| field_matches(nid_str, f, exact));
                let text_ok = text_filter.is_none_or(|f| {
                    field_matches(name_str, f, exact)
                        || field_matches(text_str, f, exact)
                        || field_matches(desc_str, f, exact)
                        || (!is_pw && field_matches(val_str, f, exact))
                });

                if role_ok && name_ok && value_ok && nid_ok && text_ok {
                    let mut redacted = false;
                    let extracted_opt: Option<Value> = match prop {
                        "text" => {
                            let candidate = name_str
                                .filter(|s| !s.trim().is_empty())
                                .or_else(|| text_str.filter(|s| !s.trim().is_empty()))
                                .or_else(|| desc_str.filter(|s| !s.trim().is_empty()));
                            if let Some(s) = candidate {
                                Some(json!(s))
                            } else if let Some(s) = val_str.filter(|s| !s.trim().is_empty()) {
                                if is_pw {
                                    redacted = true;
                                    Some(json!(determinism::REDACTED_PLACEHOLDER))
                                } else {
                                    Some(json!(s))
                                }
                            } else {
                                None
                            }
                        }
                        "name" => name_str
                            .or(text_str)
                            .filter(|s| !s.is_empty())
                            .map(|s| json!(s)),
                        "value" => map.get("value").and_then(|x| {
                            if x.is_null() {
                                None
                            } else if is_pw {
                                redacted = true;
                                Some(json!(determinism::REDACTED_PLACEHOLDER))
                            } else {
                                Some(x.clone())
                            }
                        }),
                        "title" => map.get("title").filter(|x| !x.is_null()).cloned(),
                        "description" => map.get("description").filter(|x| !x.is_null()).cloned(),
                        "role" => map.get("role").filter(|x| !x.is_null()).cloned(),
                        "ref_id" => map
                            .get("ref_id")
                            .or_else(|| map.get("ref"))
                            .filter(|x| !x.is_null())
                            .cloned(),
                        "row_text" => map.get("row_text").filter(|x| !x.is_null()).cloned(),
                        "native_id" => map.get("native_id").filter(|x| !x.is_null()).cloned(),
                        "bounds" => map.get("bounds").filter(|x| !x.is_null()).cloned(),
                        "all" => {
                            let mut obj = serde_json::Map::new();
                            for k in ["ref_id", "role", "name", "title", "description", "native_id", "row_text", "bounds"] {
                                if let Some(v) = map.get(k) {
                                    if !v.is_null() {
                                        obj.insert(k.to_string(), v.clone());
                                    }
                                }
                            }
                            for k in ["value", "text"] {
                                if let Some(v) = map.get(k) {
                                    if !v.is_null() {
                                        if is_pw {
                                            redacted = true;
                                            obj.insert(k.to_string(), json!(determinism::REDACTED_PLACEHOLDER));
                                        } else {
                                            obj.insert(k.to_string(), v.clone());
                                        }
                                    }
                                }
                            }
                            if obj.is_empty() { None } else { Some(Value::Object(obj)) }
                        }
                        _ => None,
                    };

                    if let Some(extracted_val) = extracted_opt {
                        let mut m = serde_json::Map::new();
                        if let Some(rid) = map.get("ref_id").or_else(|| map.get("ref")).and_then(|x| x.as_str()) {
                            m.insert("ref_id".to_string(), json!(rid));
                        }
                        if let Some(r) = role_str {
                            m.insert("role".to_string(), json!(r));
                        }
                        m.insert("value".to_string(), extracted_val.clone());
                        if redacted {
                            m.insert("value_redacted".to_string(), json!(true));
                        }
                        matches.push(Value::Object(m));
                        values.push(extracted_val);
                    }
                }

                if matches.len() < limit {
                    for key in ["children", "elements", "matches"] {
                        if let Some(child) = map.get(key) {
                            walk(
                                child,
                                prop,
                                exact,
                                limit,
                                role_filter,
                                text_filter,
                                name_filter,
                                value_filter,
                                native_id_filter,
                                matches,
                                values,
                            );
                            if matches.len() >= limit {
                                break;
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    let root = snap.get("tree").unwrap_or(snap);
    walk(
        root,
        prop,
        exact,
        limit,
        role_filter,
        text_filter,
        name_filter,
        value_filter,
        native_id_filter,
        &mut matches,
        &mut values,
    );

    Ok(json!({
        "count": matches.len(),
        "property": prop,
        "values": values,
        "matches": matches
    }))
}

/// Annotate a `desktop_snapshot` JSON payload with `element_count`, `tree_status`, `frame_hash`, and a visual fallback hint when sparse.
pub fn annotate_snapshot_density(val: &mut Value) {
    let count = count_snapshot_refs(val);
    let frame_hash = compute_frame_hash(val);
    let status = if count == 0 {
        "empty"
    } else if count <= 2 {
        "thin"
    } else {
        "rich"
    };
    if let Some(obj) = val.as_object_mut() {
        obj.insert("element_count".into(), json!(count));
        obj.insert("tree_status".into(), json!(status));
        obj.insert("frame_hash".into(), json!(frame_hash));
        if status != "rich" {
            obj.insert(
                "hint".into(),
                json!(
                    "Accessibility tree is sparse or empty (common in Electron/Canvas/custom-rendered windows). Use desktop_screenshot with the same app/window_id, then act via desktop_click_at / desktop_scroll_at / desktop_drag (0..1000 grid) and desktop_input_paste."
                ),
            );
        }
    }
}

#[cfg(feature = "embedded")]
fn describe_focused_window(adapter: &dyn agent_desktop_core::adapter::PlatformAdapter) -> String {
    let Ok(deadline) = agent_desktop_core::Deadline::standard() else {
        return "unknown".to_string();
    };
    match adapter.focused_window(deadline) {
        Ok(Some(w)) => format!("id='{}', app='{}', title='{}'", w.id, w.app, w.title),
        Ok(None) => "none".to_string(),
        Err(_) => "unavailable".to_string(),
    }
}

#[cfg(feature = "embedded")]
fn parse_mouse_button(s: Option<&str>) -> agent_desktop_core::MouseButton {
    match s.unwrap_or("left").to_ascii_lowercase().as_str() {
        "right" => agent_desktop_core::MouseButton::Right,
        "middle" => agent_desktop_core::MouseButton::Middle,
        _ => agent_desktop_core::MouseButton::Left,
    }
}

/// Normalize cross-platform key and modifier aliases (inspired by Freefall's `keys.rs`/`keys.py`)
/// so LLM callers can freely pass `Win+R`, `Command+C`, `Option+Tab`, `Control+Return`, `Esc`, `PgDn`, etc.
pub fn normalize_key_combo(combo: &str) -> String {
    combo
        .split('+')
        .map(|raw| {
            let trimmed = raw.trim();
            match trimmed.to_ascii_lowercase().as_str() {
                "ctrl" | "control" | "ctl" => "Ctrl".to_string(),
                "alt" | "option" | "opt" => "Alt".to_string(),
                "shift" => "Shift".to_string(),
                "cmd" | "command" => {
                    if cfg!(target_os = "macos") {
                        "Cmd".to_string()
                    } else {
                        "Meta".to_string()
                    }
                }
                "meta" | "super" | "win" | "windows" | "logo" => "Meta".to_string(),
                "enter" | "return" | "ret" => "Enter".to_string(),
                "esc" | "escape" => "Escape".to_string(),
                "bs" | "bksp" | "backspace" => "Backspace".to_string(),
                "del" | "delete" => "Delete".to_string(),
                "ins" | "insert" => "Insert".to_string(),
                "space" | "spacebar" => "Space".to_string(),
                "pgup" | "pageup" | "page_up" => "PageUp".to_string(),
                "pgdn" | "pgdown" | "pagedown" | "page_down" => "PageDown".to_string(),
                "arrowup" => "Up".to_string(),
                "arrowdown" => "Down".to_string(),
                "arrowleft" => "Left".to_string(),
                "arrowright" => "Right".to_string(),
                _ => trimmed.to_string(),
            }
        })
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("+")
}

#[cfg(feature = "embedded")]
fn parse_modifiers(val: Option<&Value>) -> Vec<agent_desktop_core::Modifier> {
    let Some(arr) = val.and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|v| v.as_str())
        .filter_map(|s| match s.to_ascii_lowercase().as_str() {
            "shift" => Some(agent_desktop_core::Modifier::Shift),
            "ctrl" | "control" | "ctl" => Some(agent_desktop_core::Modifier::Ctrl),
            "alt" | "option" | "opt" => Some(agent_desktop_core::Modifier::Alt),
            "meta" | "cmd" | "command" | "super" | "win" | "windows" | "logo" => {
                Some(agent_desktop_core::Modifier::Meta)
            }
            _ => None,
        })
        .collect()
}

#[cfg(feature = "embedded")]
fn display_descriptors_from_core(
    displays: &[agent_desktop_core::DisplayInfo],
) -> Vec<virtual_display::DisplayDescriptor> {
    displays
        .iter()
        .map(|d| virtual_display::DisplayDescriptor {
            id: d.id.clone(),
            x: d.bounds.x,
            y: d.bounds.y,
            width: d.bounds.width,
            height: d.bounds.height,
            is_primary: d.is_primary,
            scale: d.scale,
        })
        .collect()
}

#[cfg(feature = "embedded")]
fn resolve_effective_screen(
    adapter: &dyn agent_desktop_core::adapter::PlatformAdapter,
    args: &Value,
) -> Result<Option<usize>> {
    if let Some(s) = args.get("screen").and_then(|v| v.as_u64()).map(|n| n as usize) {
        return Ok(Some(s));
    }
    let want_virtual = args
        .get("virtual_display")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if !want_virtual {
        return Ok(None);
    }
    let deadline = agent_desktop_core::Deadline::standard()
        .map_err(|e| anyhow::anyhow!("{}", e))?;
    let raw_displays = adapter
        .list_displays(deadline)
        .map_err(|e| anyhow::anyhow!("{}", e))?;
    let descriptors = display_descriptors_from_core(&raw_displays);
    let vdd_status = virtual_display::probe_vdd_status();
    let idx = virtual_display::resolve_virtual_display_index(&descriptors, &vdd_status)?;
    Ok(Some(idx))
}

#[cfg(feature = "embedded")]
fn resolve_target_rect(
    adapter: &dyn agent_desktop_core::adapter::PlatformAdapter,
    app: Option<&str>,
    window_id: Option<&str>,
    screen: Option<usize>,
) -> Result<(agent_desktop_core::Rect, Option<agent_desktop_core::WindowInfo>)> {
    let deadline = agent_desktop_core::Deadline::standard()
        .map_err(|e| anyhow::anyhow!("{}", e))?;

    if let Some(wid) = window_id {
        if let Some(win) = adapter
            .window_by_id(wid, deadline)
            .map_err(|e| anyhow::anyhow!("{}", e))?
        {
            if let Some(bounds) = win.bounds {
                return Ok((bounds, Some(win)));
            }
            bail!("Window '{}' has no reported screen bounds", wid);
        }
        bail!("Window '{}' not found", wid);
    }

    if let Some(app_name) = app {
        let filter = agent_desktop_core::WindowFilter {
            focused_only: false,
            app: Some(app_name.to_string()),
        };
        let windows = adapter
            .list_windows(&filter, deadline)
            .map_err(|e| anyhow::anyhow!("{}", e))?;
        if let Some(win) = windows
            .into_iter()
            .find(|w| w.bounds.is_some_and(|b| b.width > 0.0 && b.height > 0.0))
        {
            let bounds = win.bounds.unwrap();
            return Ok((bounds, Some(win)));
        }
        bail!("No visible window with bounds found for app '{}'", app_name);
    }

    if screen.is_none() {
        if let Ok(Some(win)) = adapter.focused_window(deadline) {
            if let Some(bounds) = win.bounds {
                if bounds.width > 0.0 && bounds.height > 0.0 {
                    return Ok((bounds, Some(win)));
                }
            }
        }
    }

    let displays = adapter
        .list_displays(deadline)
        .map_err(|e| anyhow::anyhow!("{}", e))?;
    let idx = screen.unwrap_or_else(|| {
        displays
            .iter()
            .position(|d| d.is_primary)
            .unwrap_or(0)
    });
    let disp = displays
        .get(idx)
        .ok_or_else(|| anyhow::anyhow!("Display index {} out of range ({} available)", idx, displays.len()))?;
    Ok((disp.bounds, None))
}

#[cfg(feature = "embedded")]
fn focus_if_requested(
    adapter: &dyn agent_desktop_core::adapter::PlatformAdapter,
    app: Option<&str>,
    window_id: Option<&str>,
    headed: bool,
) {
    if !headed || (app.is_none() && window_id.is_none()) {
        return;
    }
    let _ = agent_desktop_core::commands::focus_window::execute(
        agent_desktop_core::commands::focus_window::FocusWindowArgs {
            window_id: window_id.map(String::from),
            app: app.map(String::from),
            title: None,
        },
        adapter,
        agent_desktop_core::InteractionPolicy::headed(),
    );
    std::thread::sleep(std::time::Duration::from_millis(80));
}


#[cfg(feature = "embedded")]
fn capture_window_snapshot(
    adapter: &dyn agent_desktop_core::adapter::PlatformAdapter,
    ctx: &agent_desktop_core::context::CommandContext,
    app: Option<&str>,
    window_id: Option<&str>,
    include_bounds: bool,
) -> Option<Value> {
    let mut snap = agent_desktop_core::commands::snapshot::execute(
        agent_desktop_core::commands::snapshot::SnapshotArgs {
            app: app.map(String::from),
            window_id: window_id.map(String::from),
            max_depth: 8,
            include_bounds,
            interactive_only: true,
            compact: true,
            surface: agent_desktop_core::SnapshotSurface::Window,
            skeleton: false,
            root_ref: None,
            timeout_ms: Some(1500),
            force_electron_a11y: false,
        },
        adapter,
        ctx,
    )
    .ok()?;
    enrich_row_context(&mut snap);
    determinism::redact_password_values(&mut snap);
    apply_snapshot_limits(&mut snap, DEFAULT_SNAPSHOT_TEXT_LIMIT, DEFAULT_SNAPSHOT_MAX_TREE_NODES);
    annotate_snapshot_density(&mut snap);
    determinism::record_snapshot(&snap);
    Some(snap)
}

#[cfg(feature = "embedded")]
fn capture_condition_snapshot(
    adapter: &dyn agent_desktop_core::adapter::PlatformAdapter,
    ctx: &agent_desktop_core::context::CommandContext,
    app: Option<&str>,
    window_id: Option<&str>,
) -> Option<Value> {
    let mut snap = agent_desktop_core::commands::snapshot::execute(
        agent_desktop_core::commands::snapshot::SnapshotArgs {
            app: app.map(String::from),
            window_id: window_id.map(String::from),
            max_depth: 8,
            include_bounds: false,
            interactive_only: false,
            compact: true,
            surface: agent_desktop_core::SnapshotSurface::Window,
            skeleton: false,
            root_ref: None,
            timeout_ms: Some(1500),
            force_electron_a11y: false,
        },
        adapter,
        ctx,
    )
    .ok()?;
    enrich_row_context(&mut snap);
    determinism::redact_password_values(&mut snap);
    apply_snapshot_limits(&mut snap, DEFAULT_SNAPSHOT_TEXT_LIMIT, DEFAULT_SNAPSHOT_MAX_TREE_NODES);
    annotate_snapshot_density(&mut snap);
    determinism::record_snapshot(&snap);
    Some(snap)
}

#[cfg(feature = "embedded")]
fn settle_click_effect(
    pre_hash: Option<&str>,
    pre_snap_ms: u64,
    args: &Value,
    adapter: &dyn agent_desktop_core::adapter::PlatformAdapter,
    ctx: &agent_desktop_core::context::CommandContext,
    app: Option<&str>,
    window_id: Option<&str>,
) -> (&'static str, u64, Option<Value>) {
    let skip_settle = args
        .get("skip_settle")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let settle_ms = args
        .get("settle_ms")
        .and_then(|v| v.as_u64())
        .unwrap_or(450)
        .min(1500);
    let Some(pre) = pre_hash else {
        return ("unknown", 0, None);
    };
    if skip_settle || settle_ms == 0 {
        return ("skipped", 0, None);
    }

    let start = std::time::Instant::now();
    // Adaptive guard for heavy Electron/UIA windows: if pre-snapshot was slow (>250ms),
    // wait once and compare instead of polling repeatedly.
    let delays: &[u64] = if pre_snap_ms > 250 {
        &[settle_ms.min(300)]
    } else {
        &[80, 120, 150]
    };

    let mut last_snap: Option<Value> = None;
    for &step_delay in delays {
        let elapsed = start.elapsed().as_millis() as u64;
        if elapsed >= settle_ms {
            break;
        }
        let sleep_for = step_delay.min(settle_ms - elapsed);
        if sleep_for > 0 {
            std::thread::sleep(std::time::Duration::from_millis(sleep_for));
        }
        if let Some(snap) = capture_window_snapshot(adapter, ctx, app, window_id, false) {
            let post_hash = snap.get("frame_hash").and_then(|v| v.as_str()).unwrap_or("");
            if !post_hash.is_empty() && post_hash != pre {
                return ("ui_changed", start.elapsed().as_millis() as u64, Some(snap));
            }
            last_snap = Some(snap);
        }
    }
    ("no_change", start.elapsed().as_millis() as u64, last_snap)
}

#[cfg(feature = "embedded")]
fn attach_post_action_observation(
    mut result: Value,
    args: &Value,
    adapter: &dyn agent_desktop_core::adapter::PlatformAdapter,
    ctx: &agent_desktop_core::context::CommandContext,
    default_wait_ms: u64,
) -> Value {
    let want_snap = args
        .get("return_snapshot")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let want_shot = args
        .get("return_screenshot")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if !want_snap && !want_shot {
        return result;
    }

    let wait_ms = args
        .get("post_action_wait_ms")
        .and_then(|v| v.as_u64())
        .unwrap_or(default_wait_ms)
        .min(5000);
    if wait_ms > 0 {
        std::thread::sleep(std::time::Duration::from_millis(wait_ms));
    }

    let app = args.get("app").and_then(|v| v.as_str()).map(String::from);
    let window_id = args.get("window_id").and_then(|v| v.as_str()).map(String::from);
    let screen = if app.is_none() && window_id.is_none() {
        resolve_effective_screen(adapter, args).ok().flatten()
    } else {
        None
    };

    if !result.is_object() {
        result = json!({ "action_result": result });
    }

    if want_snap {
        match agent_desktop_core::commands::snapshot::execute(
            agent_desktop_core::commands::snapshot::SnapshotArgs {
                app: app.clone(),
                window_id: window_id.clone(),
                max_depth: 8,
                include_bounds: false,
                interactive_only: true,
                compact: true,
                surface: agent_desktop_core::SnapshotSurface::Window,
                skeleton: false,
                root_ref: None,
                timeout_ms: None,
                force_electron_a11y: false,
            },
            adapter,
            ctx,
        ) {
            Ok(mut snap) => {
                let (text_limit, max_tree_nodes) = parse_snapshot_limits(args);
                enrich_row_context(&mut snap);
                determinism::redact_password_values(&mut snap);
                apply_snapshot_limits(&mut snap, text_limit, max_tree_nodes);
                annotate_snapshot_density(&mut snap);
                determinism::record_snapshot(&snap);
                result["post_snapshot"] = snap;
            }
            Err(e) => {
                result["post_snapshot_error"] = json!(format!("[{}] {}", e.code(), e));
            }
        }
    }

    if want_shot {
        match agent_desktop_core::commands::screenshot::execute(
            agent_desktop_core::commands::screenshot::ScreenshotArgs {
                app,
                window_id,
                screen,
                output_path: None,
            },
            adapter,
        ) {
            Ok(mut shot) => {
                if let Some(obj) = shot.as_object_mut() {
                    obj.insert("coord_space".into(), json!("0..1000"));
                }
                result["post_screenshot"] = shot;
            }
            Err(e) => {
                result["post_screenshot_error"] = json!(format!("[{}] {}", e.code(), e));
            }
        }
    }

    result
}

#[cfg(feature = "embedded")]
fn check_ref_live_states(
    adapter: &dyn agent_desktop_core::adapter::PlatformAdapter,
    ctx: &agent_desktop_core::context::CommandContext,
    ref_id: &str,
) -> Option<Vec<String>> {
    let v = agent_desktop_core::commands::get::execute(
        agent_desktop_core::commands::get::GetArgs {
            ref_id: ref_id.to_string(),
            property: agent_desktop_core::commands::get::GetProperty::States,
            timeout_ms: Some(400),
        },
        adapter,
        ctx,
    )
    .ok()?;
    let arr = v.get("value")?.as_array()?;
    Some(
        arr.iter()
            .filter_map(|x| x.as_str().map(|s| s.to_ascii_lowercase()))
            .collect(),
    )
}

#[cfg(feature = "embedded")]
fn is_ref_password_field(
    adapter: &dyn agent_desktop_core::adapter::PlatformAdapter,
    ctx: &agent_desktop_core::context::CommandContext,
    ref_id: &str,
    cached: Option<&determinism::ElementFingerprint>,
) -> bool {
    if let Some(fp) = cached {
        if fp.is_password {
            return true;
        }
    }
    if let Ok(v) = agent_desktop_core::commands::get::execute(
        agent_desktop_core::commands::get::GetArgs {
            ref_id: ref_id.to_string(),
            property: agent_desktop_core::commands::get::GetProperty::Role,
            timeout_ms: Some(300),
        },
        adapter,
        ctx,
    ) {
        if let Some(role) = v.get("value").and_then(|x| x.as_str()) {
            let rl = role.to_ascii_lowercase();
            if rl.contains("password") || rl.contains("securetext") || rl.contains("secure_text") {
                return true;
            }
        }
    }
    if let Some(states) = check_ref_live_states(adapter, ctx, ref_id) {
        if states
            .iter()
            .any(|s| s == "protected" || s == "password" || s == "secure")
        {
            return true;
        }
    }
    false
}

#[cfg(feature = "embedded")]
fn preflight_ref_action(
    ref_id: &str,
    args: &Value,
    pre_snap: Option<&Value>,
    adapter: &dyn agent_desktop_core::adapter::PlatformAdapter,
    ctx: &agent_desktop_core::context::CommandContext,
    run_guard: bool,
) -> Result<Option<determinism::ElementFingerprint>> {
    determinism::ensure_ref_not_invalidated(ref_id)?;
    let cached = determinism::lookup_fingerprint(ref_id);

    if let Some(ref fp) = cached {
        if fp.disabled && !guard::role_is_menuitem(&fp.role) {
            let still_disabled = match check_ref_live_states(adapter, ctx, ref_id) {
                Some(states) => states.iter().any(|s| s == "disabled" || s == "unavailable"),
                None => true,
            };
            if still_disabled {
                bail!(
                    "[ELEMENT_DISABLED] Target element '{}' ({} '{}') is currently disabled. Satisfy prerequisites or call desktop_snapshot to re-check before interacting.",
                    ref_id,
                    fp.role,
                    fp.name
                );
            }
        }
    }

    if run_guard {
        if let Some(snap) = pre_snap {
            let mut target_ctx = guard::find_node_context_by_ref(snap, ref_id);
            if let Some(ref fp) = cached {
                if target_ctx.self_text.is_empty() && !fp.name.is_empty() {
                    target_ctx.self_text = fp.name.clone();
                }
                if target_ctx.self_desc.is_empty() && !fp.description.is_empty() {
                    target_ctx.self_desc = fp.description.clone();
                }
                if target_ctx.row_text.is_empty() && !fp.row_text.is_empty() {
                    target_ctx.row_text = fp.row_text.clone();
                }
                target_ctx.is_password = target_ctx.is_password || fp.is_password;
                if target_ctx.target_summary == ref_id && !fp.name.is_empty() {
                    target_ctx.target_summary = fp.name.clone();
                }
            }
            guard::check_or_err(snap, args, &target_ctx, None)?;
        }
    }

    Ok(cached)
}

#[cfg(feature = "embedded")]
fn verify_write_readback(
    adapter: &dyn agent_desktop_core::adapter::PlatformAdapter,
    ctx: &agent_desktop_core::context::CommandContext,
    ref_id: &str,
    expected: &str,
    exact: bool,
    is_password: bool,
) -> Value {
    if is_password {
        return json!({
            "verified": "skipped_password",
            "elapsed_ms": 0
        });
    }
    let start = std::time::Instant::now();
    let delays = [80u64, 170, 350];
    let mut last_actual: Option<String> = None;
    for delay in delays {
        std::thread::sleep(std::time::Duration::from_millis(delay));
        let res = agent_desktop_core::commands::get::execute(
            agent_desktop_core::commands::get::GetArgs {
                ref_id: ref_id.to_string(),
                property: agent_desktop_core::commands::get::GetProperty::Value,
                timeout_ms: Some(300),
            },
            adapter,
            ctx,
        );
        if let Ok(v) = res {
            if let Some(actual) = v.get("value").and_then(|x| x.as_str()) {
                let matched = if exact {
                    actual == expected
                } else {
                    actual.contains(expected)
                };
                if matched {
                    return json!({
                        "verified": true,
                        "elapsed_ms": start.elapsed().as_millis() as u64
                    });
                }
                last_actual = Some(actual.chars().take(120).collect());
            }
        }
    }
    json!({
        "verified": false,
        "elapsed_ms": start.elapsed().as_millis() as u64,
        "actual_preview": last_actual
    })
}

#[cfg(feature = "embedded")]
#[allow(clippy::too_many_arguments)]
fn execute_batch_step_once(
    idx: usize,
    total_steps: usize,
    step: &Value,
    app: Option<&str>,
    window_id: Option<&str>,
    batch_screen: Option<usize>,
    headed: bool,
    allow_approved_hash: Option<&str>,
    batch_settle_ms: Option<&Value>,
    batch_skip_settle: Option<&Value>,
    disable_loop_guard: bool,
    loop_guard: &mut determinism::BatchLoopGuard,
    adapter_ref: &dyn agent_desktop_core::adapter::PlatformAdapter,
    ctx: &agent_desktop_core::context::CommandContext,
) -> Result<Value> {
    let action = step["action"].as_str().unwrap_or_default();
    let step_app = step.get("app").and_then(|v| v.as_str()).or(app);
    let step_wid = step.get("window_id").and_then(|v| v.as_str()).or(window_id);

    if action == "wait" {
        let ms = step.get("ms").and_then(|v| v.as_u64()).unwrap_or(300).min(15000);
        std::thread::sleep(std::time::Duration::from_millis(ms));
        return Ok(json!({ "index": idx, "action": "wait", "ms": ms, "status": "ok" }));
    }

    if action == "extract" {
        let snap = capture_condition_snapshot(adapter_ref, ctx, step_app, step_wid)
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "desktop_batch failed at step[{}] (extract): could not capture accessibility snapshot",
                    idx
                )
            })?;
        let extracted = extract_from_snapshot(&snap, step)?;
        return Ok(json!({
            "index": idx,
            "action": "extract",
            "status": "ok",
            "result": extracted
        }));
    }

    if action == "click_text" {
        let q = step
            .get("text")
            .and_then(|v| v.as_str())
            .filter(|x| !x.trim().is_empty())
            .or_else(|| {
                step.get("near_text")
                    .and_then(|v| v.as_str())
                    .filter(|x| !x.trim().is_empty())
            })
            .unwrap_or_default();
        let optional = step.get("optional").and_then(|v| v.as_bool()).unwrap_or(false);
        let nth = step.get("nth").and_then(|v| v.as_u64()).unwrap_or(0).min(20) as usize;
        let find_args = json!({
            "app": step_app,
            "window_id": step_wid,
            "root_ref": step.get("root_ref").cloned().unwrap_or(Value::Null),
            "text": q,
            "near_text": step.get("near_text").cloned().unwrap_or(Value::Null),
            "role": step.get("role").cloned().unwrap_or(Value::Null),
            "native_id": step.get("native_id").cloned().unwrap_or(Value::Null),
            "exact": step.get("exact").and_then(|v| v.as_bool()).unwrap_or(false),
            "limit": (nth + 5).min(50)
        });
        let found = exec_single_desktop_step("desktop_find", &find_args, adapter_ref, ctx)?;
        let matched_ref = found
            .get("matches")
            .and_then(|v| v.as_array())
            .and_then(|arr| arr.get(nth))
            .and_then(|m| m.get("ref_id"))
            .and_then(|v| v.as_str())
            .map(String::from);
        if let Some(ref_id) = matched_ref {
            let step_headed = step.get("headed").and_then(|v| v.as_bool()).unwrap_or(headed);
            let mut click_args = json!({
                "app": step_app,
                "window_id": step_wid,
                "ref_id": ref_id,
                "headed": step_headed,
                "return_snapshot": false,
                "return_screenshot": false
            });
            if let Some(obj) = click_args.as_object_mut() {
                if let Some(h) = allow_approved_hash {
                    obj.insert(guard::APPROVED_HASH_KEY.into(), json!(h));
                }
                if let Some(v) = step.get("settle_ms").or(batch_settle_ms).cloned() {
                    obj.insert("settle_ms".into(), v);
                }
                if let Some(v) = step.get("skip_settle").or(batch_skip_settle).cloned() {
                    obj.insert("skip_settle".into(), v);
                }
            }
            let step_ctx = agent_desktop_core::context::CommandContext::default().with_headed(step_headed);
            let res = match exec_single_desktop_step("desktop_click", &click_args, adapter_ref, &step_ctx) {
                Ok(r) => r,
                Err(e) => {
                    let msg = e.to_string();
                    if let Some(pos) = msg.find(guard::ERROR_PREFIX_BLOCKED) {
                        let j = msg[pos + guard::ERROR_PREFIX_BLOCKED.len()..].trim();
                        if let Ok(mut pv) = serde_json::from_str::<Value>(j) {
                            pv["failed_step_index"] = json!(idx);
                            bail!("{}{}", guard::ERROR_PREFIX_BLOCKED, pv);
                        }
                    }
                    return Err(e);
                }
            };
            if !disable_loop_guard {
                let eff = res.get("effect").and_then(|v| v.as_str());
                let pfh = res.get("post_frame_hash").and_then(|v| v.as_str());
                loop_guard.record_step(idx, "click_text", eff, pfh)?;
            }
            return Ok(json!({
                "index": idx,
                "action": "click_text",
                "text": q,
                "ref_id": ref_id,
                "status": "ok",
                "result": res
            }));
        } else if optional {
            return Ok(json!({
                "index": idx,
                "action": "click_text",
                "text": q,
                "status": "skipped",
                "matched": false
            }));
        } else {
            bail!(
                "desktop_batch failed at step[{}] (click_text '{}'): no matching element found (completed {}/{} steps)",
                idx,
                q,
                idx,
                total_steps
            );
        }
    }

    if action == "expect_text" || action == "expect_gone" {
        let expected = step["text"].as_str().unwrap_or_default();
        let wait_args = json!({
            "app": step_app,
            "window_id": step_wid,
            "until_text": if action == "expect_text" { json!(expected) } else { Value::Null },
            "until_gone": if action == "expect_gone" { json!(expected) } else { Value::Null },
            "timeout_ms": step.get("timeout_ms").and_then(|v| v.as_u64()).unwrap_or(800).clamp(100, 15000),
            "return_snapshot": false
        });
        let check = exec_single_desktop_step("desktop_wait_for", &wait_args, adapter_ref, ctx)?;
        if !check.get("matched").and_then(|v| v.as_bool()).unwrap_or(false) {
            bail!(
                "[EXPECTATION_FAILED] desktop_batch halted at step[{}] ({} '{}'): condition not met within {}ms (completed {}/{} steps; remaining steps were NOT dispatched)",
                idx,
                action,
                expected,
                check.get("elapsed_ms").and_then(|v| v.as_u64()).unwrap_or(0),
                idx,
                total_steps
            );
        }
        return Ok(json!({
            "index": idx,
            "action": action,
            "text": expected,
            "status": "matched",
            "elapsed_ms": check.get("elapsed_ms")
        }));
    }

    let mut step_args = step.clone();
    if let Some(obj) = step_args.as_object_mut() {
        obj.remove("if_text");
        obj.remove("repeat_until");
        obj.remove("as");
        if !obj.contains_key("app") {
            if let Some(t) = obj.get("target").and_then(|v| v.as_str()).map(String::from) {
                obj.insert("app".into(), json!(t));
            } else if let Some(a) = app {
                obj.insert("app".into(), json!(a));
            }
        }
        if !obj.contains_key("window_id") {
            if let Some(w) = window_id {
                obj.insert("window_id".into(), json!(w));
            }
        }
        if !obj.contains_key("screen") {
            let step_wants_virtual = obj
                .get("virtual_display")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if !step_wants_virtual {
                if let Some(s) = batch_screen {
                    obj.insert("screen".into(), json!(s));
                }
            }
        }
        if !obj.contains_key("headed") {
            obj.insert("headed".into(), json!(headed));
        }
        obj.insert("return_snapshot".into(), json!(false));
        obj.insert("return_screenshot".into(), json!(false));
        if let Some(h) = allow_approved_hash {
            obj.insert(guard::APPROVED_HASH_KEY.into(), json!(h));
        }
        if !obj.contains_key("settle_ms") {
            if let Some(v) = batch_settle_ms {
                obj.insert("settle_ms".into(), v.clone());
            }
        }
        if !obj.contains_key("skip_settle") {
            if let Some(v) = batch_skip_settle {
                obj.insert("skip_settle".into(), v.clone());
            }
        }
    }

    let sub_tool = match action {
        "open_app" | "focus_window" => "desktop_focus_window",
        "click" => "desktop_click",
        "double_click" | "right_click" | "triple_click" | "hover" | "focus" => {
            if let Some(obj) = step_args.as_object_mut() {
                obj.insert("kind".into(), json!(action));
            }
            "desktop_click"
        }
        "set_value" | "clear" | "select" | "check" | "uncheck" | "toggle"
        | "expand" | "collapse" | "scroll_to" => {
            if let Some(obj) = step_args.as_object_mut() {
                obj.insert("action".into(), json!(action));
                if !obj.contains_key("value") {
                    if let Some(t) = obj.get("text").cloned() {
                        obj.insert("value".into(), t);
                    }
                }
            }
            "desktop_control"
        }
        "click_at" => "desktop_click_at",
        "type" => "desktop_type",
        "input_paste" => "desktop_input_paste",
        "press" => "desktop_press",
        "scroll_at" => "desktop_scroll_at",
        other => bail!("step[{}] unsupported batch action '{}'", idx, other),
    };

    let step_ctx = agent_desktop_core::context::CommandContext::default()
        .with_headed(step_args.get("headed").and_then(|v| v.as_bool()).unwrap_or(headed));

    match exec_single_desktop_step(sub_tool, &step_args, adapter_ref, &step_ctx) {
        Ok(res) => {
            if !disable_loop_guard {
                let eff = res.get("effect").and_then(|v| v.as_str());
                let pfh = res.get("post_frame_hash").and_then(|v| v.as_str());
                loop_guard.record_step(idx, action, eff, pfh)?;
            }
            Ok(json!({
                "index": idx,
                "action": action,
                "status": "ok",
                "result": res
            }))
        }
        Err(e) => {
            let msg = e.to_string();
            if let Some(pos) = msg.find(guard::ERROR_PREFIX_BLOCKED) {
                let j = msg[pos + guard::ERROR_PREFIX_BLOCKED.len()..].trim();
                if let Ok(mut pv) = serde_json::from_str::<Value>(j) {
                    pv["failed_step_index"] = json!(idx);
                    bail!("{}{}", guard::ERROR_PREFIX_BLOCKED, pv);
                }
            }
            if msg.contains(guard::ERROR_PREFIX_STALE) {
                return Err(e);
            }
            bail!(
                "desktop_batch failed at step[{}] ({}): {} (completed {}/{} steps)",
                idx,
                action,
                e,
                idx,
                total_steps
            );
        }
    }
}

#[cfg(feature = "embedded")]
fn exec_single_desktop_step(
    tool: &str,
    args: &Value,
    adapter_ref: &dyn agent_desktop_core::adapter::PlatformAdapter,
    ctx: &agent_desktop_core::context::CommandContext,
) -> Result<Value> {
    use agent_desktop_core::{
        commands::{
            check, clear, click,
            clipboard_get::{self, ClipboardGetArgs},
            clipboard_set::{self, ClipboardSetArgs},
            close_app::{self, CloseAppArgs},
            collapse,
            dismiss_all_notifications::{self, DismissAllNotificationsArgs},
            dismiss_notification::{self, DismissNotificationArgs},
            double_click,
            drag::{self, DragArgs, DragEndpoint, WaitForScope},
            expand,
            find::{self, FindArgs, FindFilterArgs, FindSelectionArgs},
            focus,
            focus_window::{self, FocusWindowArgs},
            get::{self, GetArgs, GetProperty},
            helpers::{AppArgs, RefArgs},
            hover::{self, HoverArgs},
            list_apps::{self, ListAppsArgs},
            list_notifications::{self, ListNotificationsArgs},
            list_surfaces::{self, ListSurfacesArgs},
            list_windows::{self, ListWindowsArgs},
            maximize, minimize,
            mouse_click::{self, MouseClickArgs},
            mouse_wheel::{self, MouseWheelArgs},
            move_window::{self, MoveWindowArgs},
            notification_action::{self, NotificationActionArgs},
            press::{self, PressArgs},
            resize_window::{self, ResizeWindowArgs},
            restore, right_click,
            screenshot::{self, ScreenshotArgs},
            scroll_to,
            select::{self, SelectArgs},
            set_value::{self, SetValueArgs},
            snapshot::{self, SnapshotArgs},
            toggle, triple_click,
            type_text::{self, TypeArgs},
            uncheck,
        },
        ClipboardFormat, DeliverySemantics, InteractionPolicy, SnapshotSurface,
    };

    let app = args.get("app").and_then(|v| v.as_str());
    let window_id = args.get("window_id").and_then(|v| v.as_str());
    let virtual_display_flag = args
        .get("virtual_display")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let skip_eager_screen_resolve = tool == "desktop_window"
        && matches!(
            args.get("action").and_then(|v| v.as_str()).unwrap_or(""),
            "list_displays" | "list_surfaces" | "vdd_status" | "vdd_enable" | "vdd_disable"
        );
    let screen = if skip_eager_screen_resolve {
        None
    } else {
        resolve_effective_screen(adapter_ref, args)?
    };
    let headed = args.get("headed").and_then(|v| v.as_bool()).unwrap_or(false);

    let ref_id_for_err = args.get("ref_id").and_then(|v| v.as_str()).map(String::from);
    let map_err = |err: agent_desktop_core::AppError| -> anyhow::Error {
        let ae = err.into_adapter_error();
        let code = ae.code.as_str();
        let delivery_note = if matches!(
            ae.disposition,
            DeliverySemantics::DeliveryUncertain | DeliverySemantics::DeliveredUnverified
        ) {
            if let Some(ref rid) = ref_id_for_err {
                determinism::invalidate_snapshot_for_ref(rid);
            }
            " | [DELIVERY_UNCERTAIN: retry=unsafe] Action may have already been delivered to the OS. Do NOT blindly retry; call desktop_snapshot or desktop_screenshot to inspect live UI state first."
        } else {
            ""
        };
        if tool == "desktop_press" {
            let focused = describe_focused_window(adapter_ref);
            let has_target = window_id.is_some() || app.is_some();
            let extra_hint = if !has_target && !headed {
                "Policy blocks untargeted key presses in headless mode. Pass 'window_id' or 'app' (and optionally 'headed: true' to activate and focus the window)."
            } else if !headed {
                "Target window may not hold keyboard focus in background mode. Retry with 'headed: true' alongside 'window_id'/'app' to bring it to foreground and focus before pressing."
            } else {
                ae.suggestion
                    .as_deref()
                    .unwrap_or("Check that the target window is visible and accepts keyboard input.")
            };
            return anyhow::anyhow!(
                "[{}] {} | Current focused window: ({}) | Hint: {}{}",
                code,
                ae.message,
                focused,
                extra_hint,
                delivery_note
            );
        }
        if let Some(suggestion) = ae.suggestion.as_deref() {
            anyhow::anyhow!("[{}] {} (Hint: {}){}", code, ae.message, suggestion, delivery_note)
        } else {
            anyhow::anyhow!("[{}] {}{}", code, ae.message, delivery_note)
        }
    };

    match tool {
        "desktop_snapshot" => {
            let mut val = snapshot::execute(
                SnapshotArgs {
                    app: app.map(String::from),
                    window_id: window_id.map(String::from),
                    max_depth: args.get("max_depth").and_then(|v| v.as_u64()).unwrap_or(8).min(20) as u8,
                    include_bounds: false,
                    interactive_only: args.get("interactive_only").and_then(|v| v.as_bool()).unwrap_or(true),
                    compact: args.get("compact").and_then(|v| v.as_bool()).unwrap_or(true),
                    surface: SnapshotSurface::Window,
                    skeleton: args.get("skeleton").and_then(|v| v.as_bool()).unwrap_or(false),
                    root_ref: args.get("root_ref").and_then(|v| v.as_str()).map(String::from),
                    timeout_ms: args.get("timeout_ms").and_then(|v| v.as_u64()),
                    force_electron_a11y: false,
                },
                adapter_ref,
                ctx,
            )
            .map_err(map_err)?;
            enrich_row_context(&mut val);
            determinism::redact_password_values(&mut val);
            let (text_limit, max_tree_nodes) = parse_snapshot_limits(args);
            apply_snapshot_limits(&mut val, text_limit, max_tree_nodes);
            annotate_snapshot_density(&mut val);
            determinism::record_snapshot(&val);
            if let Some(prev) = args.get("previous_frame").and_then(|v| v.as_str()) {
                if val.get("frame_hash").and_then(|v| v.as_str()) == Some(prev) {
                    return Ok(json!({
                        "status": "ok",
                        "unchanged": true,
                        "frame_hash": prev,
                        "element_count": val.get("element_count").cloned().unwrap_or(json!(0)),
                        "tree_status": val.get("tree_status").cloned().unwrap_or(json!("unknown")),
                        "window": val.get("window").cloned().unwrap_or(Value::Null),
                        "app": val.get("app").cloned().unwrap_or(Value::Null)
                    }));
                }
            }
            Ok(val)
        }
        "desktop_find" => {
            let near_text = args
                .get("near_text")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let include_context = args
                .get("include_context")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            let mut res = find::execute(
                FindArgs {
                    app: app.map(String::from),
                    window_id: window_id.map(String::from),
                    root: args.get("root_ref").and_then(|v| v.as_str()).map(String::from),
                    surface: SnapshotSurface::Window,
                    filter: FindFilterArgs {
                        role: args.get("role").and_then(|v| v.as_str()).map(String::from),
                        name: args.get("name").and_then(|v| v.as_str()).map(String::from),
                        description: args.get("description").and_then(|v| v.as_str()).map(String::from),
                        native_id: args.get("native_id").and_then(|v| v.as_str()).map(String::from),
                        value: args.get("value").and_then(|v| v.as_str()).map(String::from),
                        text: args.get("text").and_then(|v| v.as_str()).map(String::from),
                        exact: args.get("exact").and_then(|v| v.as_bool()).unwrap_or(false),
                    },
                    states: Vec::new(),
                    selection: FindSelectionArgs {
                        count: args.get("count").and_then(|v| v.as_bool()).unwrap_or(false),
                        first: args.get("first").and_then(|v| v.as_bool()).unwrap_or(false),
                        last: false,
                        nth: None,
                        limit: Some(args.get("limit").and_then(|v| v.as_u64()).unwrap_or(20).min(100) as usize),
                    },
                    timeout_ms: args.get("timeout_ms").and_then(|v| v.as_u64()),
                },
                adapter_ref,
                ctx,
            )
            .map_err(map_err)?;

            if include_context || near_text.is_some() {
                if let Some(snap) = capture_window_snapshot(adapter_ref, ctx, app, window_id, false) {
                    let ctx_map = find_row_context_map(&snap);
                    let mut filtered_count: Option<usize> = None;
                    if let Some(matches) = res.get_mut("matches").and_then(|v| v.as_array_mut()) {
                        for m in matches.iter_mut() {
                            if let Some(obj) = m.as_object_mut() {
                                if let Some(ref_id) = obj.get("ref_id").or_else(|| obj.get("ref")).and_then(|v| v.as_str()) {
                                    if let Some((rt, na)) = ctx_map.get(ref_id) {
                                        if !rt.is_empty() {
                                            obj.insert("row_text".into(), json!(rt));
                                        }
                                        if !na.is_null() {
                                            obj.insert("nearby_actions".into(), na.clone());
                                        }
                                    }
                                }
                            }
                        }
                        if let Some(anchor) = near_text {
                            let anchor_l = anchor.to_lowercase();
                            matches.retain(|m| {
                                let rt = m.get("row_text").and_then(|v| v.as_str()).unwrap_or("").to_lowercase();
                                let nm = m.get("name").and_then(|v| v.as_str()).unwrap_or("").to_lowercase();
                                rt.contains(&anchor_l) || nm.contains(&anchor_l)
                            });
                            filtered_count = Some(matches.len());
                        }
                    }
                    if let Some(cnt) = filtered_count {
                        if let Some(obj) = res.as_object_mut() {
                            obj.insert("count".into(), json!(cnt));
                        }
                    }
                }
            }
            determinism::redact_password_values(&mut res);
            determinism::record_snapshot(&res);
            Ok(res)
        }
        "desktop_click" => {
            let ref_id = args["ref_id"].as_str().context("missing 'ref_id'")?.to_string();
            let kind = args.get("kind").and_then(|v| v.as_str()).unwrap_or("click");
            let pre_start = std::time::Instant::now();
            let pre_snap = capture_window_snapshot(adapter_ref, ctx, app, window_id, false);
            let pre_snap_ms = pre_start.elapsed().as_millis() as u64;
            let pre_hash = pre_snap
                .as_ref()
                .and_then(|s| s.get("frame_hash").and_then(|v| v.as_str()).map(String::from));
            let is_non_destructive = matches!(kind, "hover" | "focus");
            preflight_ref_action(
                &ref_id,
                args,
                pre_snap.as_ref(),
                adapter_ref,
                ctx,
                !is_non_destructive,
            )?;

            let timeout_ms = args.get("timeout_ms").and_then(|v| v.as_u64());
            let mut val = match kind {
                "click" => click::execute(RefArgs { ref_id: ref_id.clone(), timeout_ms }, adapter_ref, ctx),
                "double_click" => double_click::execute(RefArgs { ref_id: ref_id.clone(), timeout_ms }, adapter_ref, ctx),
                "right_click" => right_click::execute(RefArgs { ref_id: ref_id.clone(), timeout_ms }, adapter_ref, ctx),
                "triple_click" => triple_click::execute(RefArgs { ref_id: ref_id.clone(), timeout_ms }, adapter_ref, ctx),
                "focus" => focus::execute(RefArgs { ref_id: ref_id.clone(), timeout_ms }, adapter_ref, ctx),
                "hover" => {
                    let hover_headed = args.get("headed").and_then(|v| v.as_bool()).unwrap_or(true);
                    let hover_ctx = agent_desktop_core::context::CommandContext::default().with_headed(hover_headed);
                    hover::execute(
                        HoverArgs {
                            ref_id: Some(ref_id.clone()),
                            xy: None,
                            duration_ms: None,
                            timeout_ms,
                        },
                        adapter_ref,
                        &hover_ctx,
                    )
                }
                other => bail!("Unsupported desktop_click kind '{}' (expected click|double_click|right_click|triple_click|hover|focus)", other),
            }
            .map_err(map_err)?;

            if !val.is_object() {
                val = json!({ "action_result": val });
            }
            determinism::annotate_delivery_stop_loss(&mut val, Some(&ref_id));
            if let Some(obj) = val.as_object_mut() {
                obj.insert("kind".into(), json!(kind));
            }

            let (effect, settle_elapsed_ms, settled_snap) = settle_click_effect(
                pre_hash.as_deref(),
                pre_snap_ms,
                args,
                adapter_ref,
                ctx,
                app,
                window_id,
            );
            if let Some(obj) = val.as_object_mut() {
                obj.insert("effect".into(), json!(effect));
                obj.insert("settle_elapsed_ms".into(), json!(settle_elapsed_ms));
                if let Some(ref s) = settled_snap {
                    if let Some(fh) = s.get("frame_hash").and_then(|v| v.as_str()) {
                        obj.insert("post_frame_hash".into(), json!(fh));
                    }
                }
            }
            let want_snap = args.get("return_snapshot").and_then(|v| v.as_bool()).unwrap_or(false);
            let want_shot = args.get("return_screenshot").and_then(|v| v.as_bool()).unwrap_or(false);
            if want_snap && !want_shot {
                if let Some(s) = settled_snap {
                    val["post_snapshot"] = s;
                    return Ok(val);
                }
            }
            Ok(attach_post_action_observation(val, args, adapter_ref, ctx, 350))
        }
        "desktop_type" => {
            let ref_id = args["ref_id"].as_str().context("missing 'ref_id'")?.to_string();
            let text = args["text"].as_str().context("missing 'text'")?.to_string();
            let pre_snap = capture_window_snapshot(adapter_ref, ctx, app, window_id, false);
            let cached_fp = preflight_ref_action(&ref_id, args, pre_snap.as_ref(), adapter_ref, ctx, true)?;
            let is_pw = is_ref_password_field(adapter_ref, ctx, &ref_id, cached_fp.as_ref());

            let mut val = type_text::execute(
                TypeArgs {
                    ref_id: ref_id.clone(),
                    text: text.clone(),
                    timeout_ms: args.get("timeout_ms").and_then(|v| v.as_u64()),
                    interval_ms: None,
                },
                adapter_ref,
                ctx,
            )
            .map_err(map_err)?;
            if !val.is_object() {
                val = json!({ "action_result": val });
            }
            determinism::annotate_delivery_stop_loss(&mut val, Some(&ref_id));
            let verify = args.get("verify_readback").and_then(|v| v.as_bool()).unwrap_or(true);
            if verify {
                let rb = verify_write_readback(adapter_ref, ctx, &ref_id, &text, false, is_pw);
                val["readback"] = rb;
            }
            Ok(attach_post_action_observation(val, args, adapter_ref, ctx, 350))
        }
        "desktop_press" => {
            let normalized_combo =
                normalize_key_combo(args["combo"].as_str().context("missing 'combo'")?);
            let val = press::execute(
                PressArgs {
                    combo: normalized_combo,
                    app: app.map(String::from),
                    window_id: window_id.map(String::from),
                    force: args.get("force").and_then(|v| v.as_bool()).unwrap_or(false),
                },
                adapter_ref,
                ctx,
            )
            .map_err(map_err)?;
            Ok(attach_post_action_observation(val, args, adapter_ref, ctx, 350))
        }
        "desktop_screenshot" => {
            let mut val = screenshot::execute(
                ScreenshotArgs {
                    app: app.map(String::from),
                    window_id: window_id.map(String::from),
                    screen,
                    output_path: args
                        .get("output_path")
                        .and_then(|v| v.as_str())
                        .map(std::path::PathBuf::from),
                },
                adapter_ref,
            )
            .map_err(map_err)?;
            if let Ok((bounds, win)) = resolve_target_rect(adapter_ref, app, window_id, screen) {
                if let Some(obj) = val.as_object_mut() {
                    obj.insert("coord_space".into(), json!("0..1000"));
                    obj.insert(
                        "target_bounds".into(),
                        json!({
                            "x": bounds.x,
                            "y": bounds.y,
                            "width": bounds.width,
                            "height": bounds.height
                        }),
                    );
                    if let Some(w) = win {
                        obj.insert("window_id".into(), json!(w.id));
                        obj.insert("app".into(), json!(w.app));
                        obj.insert("title".into(), json!(w.title));
                    } else if let Some(s) = screen {
                        obj.insert("screen".into(), json!(s));
                    }
                    if virtual_display_flag {
                        obj.insert("virtual_display".into(), json!(true));
                    }
                }
            }
            Ok(val)
        }
        "desktop_click_at" => {
            let nx = args.get("x").and_then(|v| v.as_f64()).context("missing numeric 'x' (0..1000)")?;
            let ny = args.get("y").and_then(|v| v.as_f64()).context("missing numeric 'y' (0..1000)")?;
            let vis_headed = args.get("headed").and_then(|v| v.as_bool()).unwrap_or(true);
            focus_if_requested(adapter_ref, app, window_id, vis_headed);
            let (bounds, win) = resolve_target_rect(adapter_ref, app, window_id, screen)?;
            let (abs_x, abs_y) = map_normalized_point(bounds.x, bounds.y, bounds.width, bounds.height, nx, ny);
            let vis_ctx = agent_desktop_core::context::CommandContext::default().with_headed(vis_headed);
            let pre_start = std::time::Instant::now();
            let pre_snap = capture_window_snapshot(adapter_ref, &vis_ctx, app, window_id, true);
            let pre_snap_ms = pre_start.elapsed().as_millis() as u64;
            let pre_hash = pre_snap
                .as_ref()
                .and_then(|s| s.get("frame_hash").and_then(|v| v.as_str()).map(String::from));
            if let Some(ref snap) = pre_snap {
                let target_ctx = guard::hit_test_node(snap, abs_x, abs_y);
                guard::check_or_err(snap, args, &target_ctx, None)?;
            }

            let (dispatch_x, dispatch_y, target_wid, click_mode) = if !vis_headed {
                let Some(ref w) = win else {
                    bail!("Background desktop_click_at (headed=false) requires a target window (pass 'window_id' or 'app', or set headed=true for display click)");
                };
                // agent-desktop mouse_click_for_window expects window-relative coordinates
                let (rel_x, rel_y) = map_normalized_point(0.0, 0.0, bounds.width, bounds.height, nx, ny);
                (rel_x, rel_y, Some(w.id.clone()), "background_window")
            } else {
                (abs_x, abs_y, None, "headed_screen")
            };

            let mut val = mouse_click::execute(
                MouseClickArgs {
                    x: dispatch_x,
                    y: dispatch_y,
                    button: parse_mouse_button(args.get("button").and_then(|v| v.as_str())),
                    count: args.get("count").and_then(|v| v.as_u64()).unwrap_or(1).clamp(1, 3) as u32,
                    modifiers: parse_modifiers(args.get("modifiers")),
                    window_id: target_wid,
                },
                adapter_ref,
                &vis_ctx,
            )
            .map_err(map_err)?;
            let (effect, settle_elapsed_ms, settled_snap) = settle_click_effect(
                pre_hash.as_deref(),
                pre_snap_ms,
                args,
                adapter_ref,
                &vis_ctx,
                app,
                window_id,
            );
            if !val.is_object() {
                val = json!({ "action_result": val });
            }
            determinism::annotate_delivery_stop_loss(&mut val, None);
            if let Some(obj) = val.as_object_mut() {
                obj.insert("normalized_x".into(), json!(nx));
                obj.insert("normalized_y".into(), json!(ny));
                obj.insert("click_mode".into(), json!(click_mode));
                obj.insert("effect".into(), json!(effect));
                obj.insert("settle_elapsed_ms".into(), json!(settle_elapsed_ms));
                if let Some(ref s) = settled_snap {
                    if let Some(fh) = s.get("frame_hash").and_then(|v| v.as_str()) {
                        obj.insert("post_frame_hash".into(), json!(fh));
                    }
                }
                if let Some(w) = win {
                    obj.insert("target_window_id".into(), json!(w.id));
                }
            }
            let want_snap = args.get("return_snapshot").and_then(|v| v.as_bool()).unwrap_or(false);
            let want_shot = args.get("return_screenshot").and_then(|v| v.as_bool()).unwrap_or(false);
            if want_snap && !want_shot {
                if let Some(s) = settled_snap {
                    val["post_snapshot"] = s;
                    return Ok(val);
                }
            }
            Ok(attach_post_action_observation(val, args, adapter_ref, &vis_ctx, 500))
        }
        "desktop_scroll_at" => {
            let nx = args.get("x").and_then(|v| v.as_f64()).context("missing numeric 'x' (0..1000)")?;
            let ny = args.get("y").and_then(|v| v.as_f64()).context("missing numeric 'y' (0..1000)")?;
            let vis_headed = args.get("headed").and_then(|v| v.as_bool()).unwrap_or(true);
            focus_if_requested(adapter_ref, app, window_id, vis_headed);
            let (bounds, _) = resolve_target_rect(adapter_ref, app, window_id, screen)?;
            let (abs_x, abs_y) = map_normalized_point(bounds.x, bounds.y, bounds.width, bounds.height, nx, ny);
            let amount = args.get("amount").and_then(|v| v.as_f64()).unwrap_or(3.0).clamp(1.0, 20.0);
            let (dx, dy) = match args.get("direction").and_then(|v| v.as_str()).unwrap_or("down") {
                "up" => (0.0, amount),
                "down" => (0.0, -amount),
                "left" => (-amount, 0.0),
                "right" => (amount, 0.0),
                _ => (0.0, -amount),
            };
            let vis_ctx = agent_desktop_core::context::CommandContext::default().with_headed(true);
            let val = mouse_wheel::execute(
                MouseWheelArgs {
                    x: abs_x,
                    y: abs_y,
                    dx,
                    dy,
                    modifiers: Vec::new(),
                },
                adapter_ref,
                &vis_ctx,
            )
            .map_err(map_err)?;
            Ok(attach_post_action_observation(val, args, adapter_ref, &vis_ctx, 400))
        }
        "desktop_drag" => {
            let vis_headed = args.get("headed").and_then(|v| v.as_bool()).unwrap_or(true);
            focus_if_requested(adapter_ref, app, window_id, vis_headed);
            let from_ref = args.get("from_ref").and_then(|v| v.as_str()).map(String::from);
            let to_ref = args.get("to_ref").and_then(|v| v.as_str()).map(String::from);

            let (from_xy, to_xy) = if from_ref.is_none() || to_ref.is_none() {
                let (bounds, _) = resolve_target_rect(adapter_ref, app, window_id, screen)?;
                let f = match (
                    args.get("from_x").and_then(|v| v.as_f64()),
                    args.get("from_y").and_then(|v| v.as_f64()),
                ) {
                    (Some(nx), Some(ny)) => Some(map_normalized_point(
                        bounds.x,
                        bounds.y,
                        bounds.width,
                        bounds.height,
                        nx,
                        ny,
                    )),
                    _ => None,
                };
                let t = match (
                    args.get("to_x").and_then(|v| v.as_f64()),
                    args.get("to_y").and_then(|v| v.as_f64()),
                ) {
                    (Some(nx), Some(ny)) => Some(map_normalized_point(
                        bounds.x,
                        bounds.y,
                        bounds.width,
                        bounds.height,
                        nx,
                        ny,
                    )),
                    _ => None,
                };
                (f, t)
            } else {
                (None, None)
            };

            let vis_ctx = agent_desktop_core::context::CommandContext::default().with_headed(true);
            let val = drag::execute(
                DragArgs {
                    from: DragEndpoint { ref_id: from_ref, xy: from_xy },
                    to: DragEndpoint { ref_id: to_ref, xy: to_xy },
                    duration_ms: args.get("duration_ms").and_then(|v| v.as_u64()),
                    drop_delay_ms: None,
                    timeout_ms: args.get("timeout_ms").and_then(|v| v.as_u64()),
                    wait_for_scope: WaitForScope::To,
                },
                adapter_ref,
                &vis_ctx,
            )
            .map_err(map_err)?;
            Ok(attach_post_action_observation(val, args, adapter_ref, &vis_ctx, 500))
        }
        "desktop_input_paste" => {
            let text = args["text"].as_str().context("missing 'text'")?.to_string();
            let replace = args.get("replace").and_then(|v| v.as_bool()).unwrap_or(false);
            let submit = args.get("submit").and_then(|v| v.as_bool()).unwrap_or(false);
            let vis_ctx = agent_desktop_core::context::CommandContext::default().with_headed(true);

            // 1. Focus target window / click target field if specified
            focus_if_requested(adapter_ref, app, window_id, true);
            if let Some(ref_id) = args.get("ref_id").and_then(|v| v.as_str()) {
                let pre_snap = capture_window_snapshot(adapter_ref, &vis_ctx, app, window_id, false);
                preflight_ref_action(ref_id, args, pre_snap.as_ref(), adapter_ref, &vis_ctx, true)?;
                click::execute(
                    RefArgs {
                        ref_id: ref_id.to_string(),
                        timeout_ms: None,
                    },
                    adapter_ref,
                    &vis_ctx,
                )
                .map_err(map_err)?;
                std::thread::sleep(std::time::Duration::from_millis(60));
            } else if let (Some(nx), Some(ny)) = (
                args.get("x").and_then(|v| v.as_f64()),
                args.get("y").and_then(|v| v.as_f64()),
            ) {
                let (bounds, _) = resolve_target_rect(adapter_ref, app, window_id, screen)?;
                let (abs_x, abs_y) = map_normalized_point(bounds.x, bounds.y, bounds.width, bounds.height, nx, ny);
                mouse_click::execute(
                    MouseClickArgs {
                        x: abs_x,
                        y: abs_y,
                        button: agent_desktop_core::MouseButton::Left,
                        count: 1,
                        modifiers: Vec::new(),
                        window_id: None,
                    },
                    adapter_ref,
                    &vis_ctx,
                )
                .map_err(map_err)?;
                std::thread::sleep(std::time::Duration::from_millis(60));
            }

            // 2. Snapshot current text clipboard
            let prev_clip: Option<String> = clipboard_get::execute(
                ClipboardGetArgs {
                    format: Some(ClipboardFormat::Text),
                    out: None,
                },
                adapter_ref,
                &vis_ctx,
            )
            .ok()
            .and_then(|v| v.get("text").and_then(|t| t.as_str()).map(String::from));

            // 3. Write text to clipboard
            clipboard_set::execute(
                ClipboardSetArgs {
                    text: Some(text.clone()),
                    image: None,
                    file_urls: Vec::new(),
                },
                adapter_ref,
                InteractionPolicy::headed(),
            )
            .map_err(map_err)?;

            let select_all_combo = if cfg!(target_os = "macos") { "Cmd+A" } else { "Ctrl+A" };
            let paste_combo = if cfg!(target_os = "macos") { "Cmd+V" } else { "Ctrl+V" };

            // 4. Optional select-all + paste + optional Enter
            let paste_res = (|| -> Result<()> {
                if replace {
                    press::execute(
                        PressArgs {
                            combo: select_all_combo.to_string(),
                            app: app.map(String::from),
                            window_id: window_id.map(String::from),
                            force: false,
                        },
                        adapter_ref,
                        &vis_ctx,
                    )
                    .map_err(map_err)?;
                    std::thread::sleep(std::time::Duration::from_millis(40));
                }
                press::execute(
                    PressArgs {
                        combo: paste_combo.to_string(),
                        app: app.map(String::from),
                        window_id: window_id.map(String::from),
                        force: false,
                    },
                    adapter_ref,
                    &vis_ctx,
                )
                .map_err(map_err)?;
                if submit {
                    std::thread::sleep(std::time::Duration::from_millis(60));
                    press::execute(
                        PressArgs {
                            combo: "Enter".to_string(),
                            app: app.map(String::from),
                            window_id: window_id.map(String::from),
                            force: false,
                        },
                        adapter_ref,
                        &vis_ctx,
                    )
                    .map_err(map_err)?;
                }
                Ok(())
            })();

            // 5. Restore original text clipboard
            std::thread::sleep(std::time::Duration::from_millis(120));
            let mut restored = false;
            if let Some(old_text) = prev_clip {
                restored = clipboard_set::execute(
                    ClipboardSetArgs {
                        text: Some(old_text),
                        image: None,
                        file_urls: Vec::new(),
                    },
                    adapter_ref,
                    InteractionPolicy::headed(),
                )
                .is_ok();
            }

            paste_res?;
            let val = json!({
                "status": "ok",
                "method": "clipboard_paste",
                "chars": text.chars().count(),
                "replace": replace,
                "submit": submit,
                "clipboard_restored": restored
            });
            Ok(attach_post_action_observation(val, args, adapter_ref, &vis_ctx, 450))
        }
        "desktop_wait_for" => {
            let until_text = args.get("until_text").and_then(|v| v.as_str()).filter(|s| !s.is_empty());
            let until_gone = args.get("until_gone").and_then(|v| v.as_str()).filter(|s| !s.is_empty());
            let until_frame = args.get("until_frame_changed").and_then(|v| v.as_str()).filter(|s| !s.is_empty());
            if until_text.is_none() && until_gone.is_none() && until_frame.is_none() {
                bail!("desktop_wait_for requires at least one of 'until_text', 'until_gone', or 'until_frame_changed'");
            }
            let timeout_ms = args.get("timeout_ms").and_then(|v| v.as_u64()).unwrap_or(3000).clamp(100, 15000);
            let max_depth = args.get("max_depth").and_then(|v| v.as_u64()).unwrap_or(8).min(20) as u8;
            let want_snap = args.get("return_snapshot").and_then(|v| v.as_bool()).unwrap_or(false);

            let start = std::time::Instant::now();
            let backoff = [35u64, 60, 100, 180, 300];
            let mut polls = 0usize;
                        let mut last_snap: Option<Value> = None;

            loop {
                polls += 1;
                let mut snap = snapshot::execute(
                    SnapshotArgs {
                        app: app.map(String::from),
                        window_id: window_id.map(String::from),
                        max_depth,
                        include_bounds: false,
                        interactive_only: false,
                        compact: true,
                        surface: SnapshotSurface::Window,
                        skeleton: false,
                        root_ref: None,
                        timeout_ms: Some(2500),
                        force_electron_a11y: false,
                    },
                    adapter_ref,
                    ctx,
                )
                .map_err(map_err)?;
                annotate_snapshot_density(&mut snap);
                let cur_hash = snap
                    .get("frame_hash")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string();

                let text_ok = until_text.is_none_or(|t| tree_contains_text(&snap, t));
                let gone_ok = until_gone.is_none_or(|t| !tree_contains_text(&snap, t));
                let frame_ok = until_frame.is_none_or(|prev| cur_hash != prev);

                if want_snap {
                    last_snap = Some(snap);
                }

                if text_ok && gone_ok && frame_ok {
                    let mut out = json!({
                        "status": "matched",
                        "matched": true,
                        "elapsed_ms": start.elapsed().as_millis() as u64,
                        "polls": polls,
                        "frame_hash": cur_hash
                    });
                    if let Some(s) = last_snap {
                        out["snapshot"] = s;
                    }
                    return Ok(out);
                }

                let elapsed = start.elapsed().as_millis() as u64;
                if elapsed >= timeout_ms {
                    let mut out = json!({
                        "status": "timeout",
                        "matched": false,
                        "elapsed_ms": elapsed,
                        "polls": polls,
                        "frame_hash": cur_hash,
                        "until_text": until_text,
                        "until_gone": until_gone,
                        "until_frame_changed": until_frame
                    });
                    if let Some(s) = last_snap {
                        out["snapshot"] = s;
                    }
                    return Ok(out);
                }

                let delay = backoff[(polls - 1).min(backoff.len() - 1)].min(timeout_ms - elapsed);
                std::thread::sleep(std::time::Duration::from_millis(delay));
            }
        }
        "desktop_batch" => {
            let steps = args
                .get("steps")
                .and_then(|v| v.as_array())
                .context("missing 'steps' array")?;
            if steps.is_empty() {
                bail!("'steps' array must not be empty");
            }
            if steps.len() > 12 {
                bail!("'steps' supports at most 12 actions per batch (got {})", steps.len());
            }
            let dry_run = args.get("dry_run").and_then(|v| v.as_bool()).unwrap_or(false);

            let mut plan_preview = Vec::with_capacity(steps.len());
            for (idx, step) in steps.iter().enumerate() {
                plan_preview.push(validate_batch_step(step, idx, true)?);
            }

            if dry_run {
                let target_info = resolve_target_rect(adapter_ref, app, window_id, screen)
                    .ok()
                    .map(|(b, w)| {
                        json!({
                            "bounds": { "x": b.x, "y": b.y, "width": b.width, "height": b.height },
                            "window_id": w.as_ref().map(|x| x.id.clone()),
                            "app": w.as_ref().map(|x| x.app.clone()),
                            "title": w.as_ref().map(|x| x.title.clone())
                        })
                    });
                return Ok(json!({
                    "status": "dry_run_ok",
                    "dry_run": true,
                    "validated_steps": plan_preview.len(),
                    "plan": plan_preview,
                    "target_window": target_info
                }));
            }

            let resume_step = args
                .get(guard::RESUME_STEP_KEY)
                .and_then(|v| v.as_u64())
                .unwrap_or(0) as usize;
            let batch_approved_hash = args
                .get(guard::APPROVED_HASH_KEY)
                .and_then(|v| v.as_str())
                .map(String::from);
            let batch_settle_ms = args.get("settle_ms").cloned();
            let batch_skip_settle = args.get("skip_settle").cloned();
            let disable_loop_guard = args
                .get("disable_loop_guard")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let mut loop_guard = determinism::BatchLoopGuard::default();

            let mut step_results = Vec::with_capacity(steps.len());
            let mut extracted_map = serde_json::Map::new();

            for (idx, step) in steps.iter().enumerate() {
                if idx < resume_step {
                    step_results.push(json!({ "index": idx, "status": "resumed_skip" }));
                    continue;
                }
                let action = step["action"].as_str().unwrap_or_default();
                let step_app = step.get("app").and_then(|v| v.as_str()).or(app);
                let step_wid = step.get("window_id").and_then(|v| v.as_str()).or(window_id);

                // Optional conditional guard: skip step when current window tree lacks `if_text`.
                if let Some(cond) = step
                    .get("if_text")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    let cond_snap = capture_condition_snapshot(adapter_ref, ctx, step_app, step_wid)
                        .ok_or_else(|| {
                            anyhow::anyhow!(
                                "desktop_batch failed at step[{}] ({}): could not capture snapshot for if_text '{}'",
                                idx,
                                action,
                                cond
                            )
                        })?;
                    if !tree_contains_text(&cond_snap, cond) {
                        step_results.push(json!({
                            "index": idx,
                            "action": action,
                            "status": "skipped",
                            "reason": "if_text_not_matched",
                            "if_text": cond
                        }));
                        continue;
                    }
                }

                let approved_for_step = if idx == resume_step {
                    batch_approved_hash.as_deref()
                } else {
                    None
                };

                // Bounded repeat_until loop (either dedicated action='repeat_until' or modifier on any step).
                let step_outcome = if let Some(repeat_spec) = step.get("repeat_until").filter(|v| !v.is_null()) {
                    let max_attempts = repeat_spec
                        .get("max_attempts")
                        .and_then(|v| v.as_u64())
                        .map(|n| n as usize)
                        .unwrap_or(DEFAULT_REPEAT_MAX_ATTEMPTS)
                        .clamp(1, HARD_MAX_REPEAT_ATTEMPTS);
                    let interval_ms = repeat_spec
                        .get("interval_ms")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(DEFAULT_REPEAT_INTERVAL_MS)
                        .min(MAX_REPEAT_INTERVAL_MS);
                    let optional = step.get("optional").and_then(|v| v.as_bool()).unwrap_or(false);
                    let wait_frame_bool = repeat_spec
                        .get("until_frame_changed")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);

                    let initial_snap = capture_condition_snapshot(adapter_ref, ctx, step_app, step_wid);
                    let initial_hash = initial_snap
                        .as_ref()
                        .and_then(|s| s.get("frame_hash").and_then(|v| v.as_str()).map(String::from));

                    let already_satisfied = !wait_frame_bool
                        && initial_snap
                            .as_ref()
                            .is_some_and(|snap| repeat_condition_met(repeat_spec, snap, initial_hash.as_deref()));

                    if already_satisfied {
                        json!({
                            "index": idx,
                            "action": action,
                            "status": "matched",
                            "attempts": 0,
                            "already_satisfied": true
                        })
                    } else {
                        let mut prev_hash = initial_hash.clone();
                        let mut attempts_done = 0usize;
                        let mut matched = false;
                        let mut last_result = Value::Null;
                        let inner_steps_opt = if action == "repeat_until" {
                            step.get("steps").and_then(|v| v.as_array())
                        } else {
                            None
                        };

                        for attempt in 1..=max_attempts {
                            attempts_done = attempt;
                            if let Some(inner_steps) = inner_steps_opt {
                                let mut sub_out = Vec::with_capacity(inner_steps.len());
                                for (si, sub) in inner_steps.iter().enumerate() {
                                    let sr = execute_batch_step_once(
                                        si,
                                        inner_steps.len(),
                                        sub,
                                        step_app,
                                        step_wid,
                                        screen,
                                        headed,
                                        if attempt == 1 && si == 0 { approved_for_step } else { None },
                                        batch_settle_ms.as_ref(),
                                        batch_skip_settle.as_ref(),
                                        true,
                                        &mut loop_guard,
                                        adapter_ref,
                                        ctx,
                                    )?;
                                    sub_out.push(sr);
                                }
                                last_result = json!({ "sub_steps": sub_out });
                            } else {
                                last_result = execute_batch_step_once(
                                    idx,
                                    steps.len(),
                                    step,
                                    app,
                                    window_id,
                                    screen,
                                    headed,
                                    if attempt == 1 { approved_for_step } else { None },
                                    batch_settle_ms.as_ref(),
                                    batch_skip_settle.as_ref(),
                                    true,
                                    &mut loop_guard,
                                    adapter_ref,
                                    ctx,
                                )?;
                            }

                            if interval_ms > 0 {
                                std::thread::sleep(std::time::Duration::from_millis(interval_ms));
                            }

                            if let Some(post_snap) = capture_condition_snapshot(adapter_ref, ctx, step_app, step_wid) {
                                let post_hash = post_snap
                                    .get("frame_hash")
                                    .and_then(|v| v.as_str())
                                    .map(String::from);
                                let satisfied = repeat_condition_met(repeat_spec, &post_snap, initial_hash.as_deref());
                                if !disable_loop_guard && !satisfied {
                                    let eff = match (prev_hash.as_deref(), post_hash.as_deref()) {
                                        (Some(a), Some(b)) if a == b => Some("no_change"),
                                        (Some(a), Some(b)) if a != b => Some("ui_changed"),
                                        _ => last_result
                                            .get("result")
                                            .and_then(|r| r.get("effect"))
                                            .and_then(|v| v.as_str()),
                                    };
                                    loop_guard.record_step(idx, action, eff, post_hash.as_deref())?;
                                }
                                if satisfied {
                                    matched = true;
                                    break;
                                }
                                prev_hash = post_hash;
                            }
                        }

                        if matched {
                            json!({
                                "index": idx,
                                "action": action,
                                "status": "matched",
                                "attempts": attempts_done,
                                "result": last_result
                            })
                        } else if optional {
                            json!({
                                "index": idx,
                                "action": action,
                                "status": "max_attempts_reached",
                                "matched": false,
                                "attempts": attempts_done,
                                "result": last_result
                            })
                        } else {
                            bail!(
                                "[REPEAT_UNTIL_EXHAUSTED] desktop_batch step[{}] ({}): condition not met after {} attempt(s)",
                                idx,
                                action,
                                max_attempts
                            );
                        }
                    }
                } else {
                    execute_batch_step_once(
                        idx,
                        steps.len(),
                        step,
                        app,
                        window_id,
                        screen,
                        headed,
                        approved_for_step,
                        batch_settle_ms.as_ref(),
                        batch_skip_settle.as_ref(),
                        disable_loop_guard,
                        &mut loop_guard,
                        adapter_ref,
                        ctx,
                    )?
                };

                if let Some(alias) = step
                    .get("as")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    let val_to_store = step_outcome
                        .get("result")
                        .and_then(|r| r.get("values"))
                        .or_else(|| step_outcome.get("result"))
                        .cloned()
                        .unwrap_or(Value::Null);
                    extracted_map.insert(alias.to_string(), val_to_store);
                }

                step_results.push(step_outcome);
            }

            let mut val = json!({
                "status": "ok",
                "completed_steps": step_results.len(),
                "steps": step_results
            });
            if !extracted_map.is_empty() {
                val["extracted"] = Value::Object(extracted_map);
            }
            Ok(attach_post_action_observation(val, args, adapter_ref, ctx, 350))
        }
        "desktop_list_windows" => list_windows::execute(
            ListWindowsArgs {
                app: app.map(String::from),
                timeout_ms: args.get("timeout_ms").and_then(|v| v.as_u64()),
            },
            adapter_ref,
        )
        .map_err(map_err),
        "desktop_list_apps" => list_apps::execute(
            ListAppsArgs {
                app: app.map(String::from),
                timeout_ms: args.get("timeout_ms").and_then(|v| v.as_u64()),
            },
            adapter_ref,
        )
        .map_err(map_err),
        "desktop_focus_window" => focus_window::execute(
            FocusWindowArgs {
                window_id: window_id.map(String::from),
                app: app.map(String::from),
                title: args.get("title").and_then(|v| v.as_str()).map(String::from),
            },
            adapter_ref,
            InteractionPolicy::headed(),
        )
        .map_err(map_err),
        "desktop_close_app" => close_app::execute(
            CloseAppArgs {
                app: args["app"].as_str().context("missing 'app'")?.to_string(),
                window_id: window_id.map(String::from),
                force: args.get("force").and_then(|v| v.as_bool()).unwrap_or(false),
                policy: InteractionPolicy::headless(),
            },
            adapter_ref,
        )
        .map_err(map_err),
        "desktop_control" => {
            let action = args
                .get("action")
                .and_then(|v| v.as_str())
                .context("missing 'action'")?;
            let ref_id = args
                .get("ref_id")
                .and_then(|v| v.as_str())
                .context("missing 'ref_id'")?
                .to_string();
            let timeout_ms = args.get("timeout_ms").and_then(|v| v.as_u64());

            if action == "get" {
                determinism::ensure_ref_not_invalidated(&ref_id)?;
                let prop_str = args
                    .get("property")
                    .and_then(|v| v.as_str())
                    .unwrap_or("text");
                let property = match prop_str {
                    "text" => GetProperty::Text,
                    "value" => GetProperty::Value,
                    "title" => GetProperty::Title,
                    "bounds" => GetProperty::Bounds,
                    "role" => GetProperty::Role,
                    "states" => GetProperty::States,
                    other => bail!("Unsupported desktop_control get property '{}' (expected text|value|title|bounds|role|states)", other),
                };
                let cached = determinism::lookup_fingerprint(&ref_id);
                let is_pw = matches!(property, GetProperty::Text | GetProperty::Value)
                    && is_ref_password_field(adapter_ref, ctx, &ref_id, cached.as_ref());
                let mut val = get::execute(
                    GetArgs {
                        ref_id: ref_id.clone(),
                        property,
                        timeout_ms,
                    },
                    adapter_ref,
                    ctx,
                )
                .map_err(map_err)?;
                determinism::redact_get_response_if_password(&mut val, is_pw);
                return Ok(val);
            }

            let pre_snap = capture_window_snapshot(adapter_ref, ctx, app, window_id, false);
            let cached_fp = preflight_ref_action(
                &ref_id,
                args,
                pre_snap.as_ref(),
                adapter_ref,
                ctx,
                action != "scroll_to",
            )?;

            let mut set_val_expected: Option<String> = None;
            let mut val = match action {
                "set_value" => {
                    let value = args
                        .get("value")
                        .and_then(|v| v.as_str())
                        .context("desktop_control action='set_value' requires 'value'")?
                        .to_string();
                    set_val_expected = Some(value.clone());
                    set_value::execute(
                        SetValueArgs {
                            ref_id: ref_id.clone(),
                            value,
                            timeout_ms,
                        },
                        adapter_ref,
                        ctx,
                    )
                }
                "clear" => clear::execute(RefArgs { ref_id: ref_id.clone(), timeout_ms }, adapter_ref, ctx),
                "select" => {
                    let value = args
                        .get("value")
                        .and_then(|v| v.as_str())
                        .context("desktop_control action='select' requires 'value'")?
                        .to_string();
                    select::execute(
                        SelectArgs {
                            ref_id: ref_id.clone(),
                            value,
                            timeout_ms,
                        },
                        adapter_ref,
                        ctx,
                    )
                }
                "check" => check::execute(RefArgs { ref_id: ref_id.clone(), timeout_ms }, adapter_ref, ctx),
                "uncheck" => uncheck::execute(RefArgs { ref_id: ref_id.clone(), timeout_ms }, adapter_ref, ctx),
                "toggle" => toggle::execute(RefArgs { ref_id: ref_id.clone(), timeout_ms }, adapter_ref, ctx),
                "expand" => expand::execute(RefArgs { ref_id: ref_id.clone(), timeout_ms }, adapter_ref, ctx),
                "collapse" => collapse::execute(RefArgs { ref_id: ref_id.clone(), timeout_ms }, adapter_ref, ctx),
                "scroll_to" => scroll_to::execute(RefArgs { ref_id: ref_id.clone(), timeout_ms }, adapter_ref, ctx),
                other => bail!("Unsupported desktop_control action '{}'", other),
            }
            .map_err(map_err)?;

            if !val.is_object() {
                val = json!({ "action_result": val });
            }
            determinism::annotate_delivery_stop_loss(&mut val, Some(&ref_id));
            if let Some(obj) = val.as_object_mut() {
                obj.insert("control_action".into(), json!(action));
            }
            if let Some(expected) = set_val_expected {
                let verify = args.get("verify_readback").and_then(|v| v.as_bool()).unwrap_or(true);
                if verify {
                    let is_pw = is_ref_password_field(adapter_ref, ctx, &ref_id, cached_fp.as_ref());
                    val["readback"] = verify_write_readback(adapter_ref, ctx, &ref_id, &expected, true, is_pw);
                }
            }
            Ok(attach_post_action_observation(val, args, adapter_ref, ctx, 350))
        }
        "desktop_window" => {
            let action = args
                .get("action")
                .and_then(|v| v.as_str())
                .context("missing 'action'")?;
            let make_policy = || {
                if headed {
                    InteractionPolicy::headed()
                } else {
                    InteractionPolicy::headless()
                }
            };
            match action {
                "list_displays" => {
                    let deadline = agent_desktop_core::Deadline::standard()
                        .map_err(|e| anyhow::anyhow!("{}", e))?;
                    let raw_displays = adapter_ref
                        .list_displays(deadline)
                        .map_err(|e| anyhow::anyhow!("{}", e))?;
                    let descriptors = display_descriptors_from_core(&raw_displays);
                    let vdd_status = virtual_display::probe_vdd_status();
                    return Ok(virtual_display::build_enriched_displays_payload(
                        &descriptors,
                        &vdd_status,
                    ));
                }
                "vdd_status" => {
                    let vdd_status = virtual_display::probe_vdd_status();
                    return Ok(vdd_status.to_json());
                }
                "vdd_enable" => {
                    let device_id = args.get("device_id").and_then(|v| v.as_str());
                    return virtual_display::toggle_vdd_device(true, device_id);
                }
                "vdd_disable" => {
                    let device_id = args.get("device_id").and_then(|v| v.as_str());
                    return virtual_display::toggle_vdd_device(false, device_id);
                }
                "list_surfaces" => {
                    return list_surfaces::execute(
                        ListSurfacesArgs {
                            app: app.map(String::from),
                            window_id: window_id.map(String::from),
                        },
                        adapter_ref,
                    )
                    .map_err(map_err);
                }
                "move_to_display" => {
                    let deadline = agent_desktop_core::Deadline::standard()
                        .map_err(|e| anyhow::anyhow!("{}", e))?;
                    let raw_displays = adapter_ref
                        .list_displays(deadline)
                        .map_err(|e| anyhow::anyhow!("{}", e))?;
                    let descriptors = display_descriptors_from_core(&raw_displays);
                    let target_idx = if let Some(s) = screen {
                        s
                    } else {
                        let vdd_status = virtual_display::probe_vdd_status();
                        virtual_display::resolve_virtual_display_index(&descriptors, &vdd_status)?
                    };
                    let target_desc = descriptors.get(target_idx).ok_or_else(|| {
                        anyhow::anyhow!(
                            "Target display index {} out of range ({} available)",
                            target_idx,
                            descriptors.len()
                        )
                    })?;

                    let (current_bounds, win_opt) =
                        resolve_target_rect(adapter_ref, app, window_id, None)?;
                    let target_win = win_opt.ok_or_else(|| {
                        anyhow::anyhow!(
                            "desktop_window action='move_to_display' requires a target window (pass 'app' or 'window_id', or focus a window first)"
                        )
                    })?;
                    let target_wid = target_win.id.clone();
                    let target_app = if !target_win.app.is_empty() {
                        Some(target_win.app.clone())
                    } else {
                        app.map(String::from)
                    };

                    let was_minimized = target_win.state.minimized.unwrap_or(false);
                    let _ = restore::execute(
                        AppArgs {
                            app: target_app.clone(),
                            window_id: Some(target_wid.clone()),
                        },
                        adapter_ref,
                        make_policy(),
                    );
                    if was_minimized {
                        std::thread::sleep(std::time::Duration::from_millis(80));
                    }

                    let bounds_tuple = if !was_minimized
                        && current_bounds.width > 0.0
                        && current_bounds.height > 0.0
                    {
                        Some((
                            current_bounds.x,
                            current_bounds.y,
                            current_bounds.width,
                            current_bounds.height,
                        ))
                    } else {
                        None
                    };
                    let plan = virtual_display::compute_move_to_display_geometry(
                        target_desc,
                        bounds_tuple,
                        40.0,
                    );

                    move_window::execute(
                        MoveWindowArgs {
                            app: target_app.clone(),
                            window_id: Some(target_wid.clone()),
                            x: plan.target_x,
                            y: plan.target_y,
                        },
                        adapter_ref,
                        make_policy(),
                    )
                    .map_err(map_err)?;

                    if let (Some(rw), Some(rh)) = (plan.resize_width, plan.resize_height) {
                        resize_window::execute(
                            ResizeWindowArgs {
                                app: target_app.clone(),
                                window_id: Some(target_wid.clone()),
                                width: rw,
                                height: rh,
                            },
                            adapter_ref,
                            make_policy(),
                        )
                        .map_err(map_err)?;
                    }

                    let want_maximize = args
                        .get("maximize")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    if want_maximize {
                        maximize::execute(
                            AppArgs {
                                app: target_app.clone(),
                                window_id: Some(target_wid.clone()),
                            },
                            adapter_ref,
                            make_policy(),
                        )
                        .map_err(map_err)?;
                    }

                    let mut val = json!({
                        "status": "ok",
                        "window_action": "move_to_display",
                        "window_id": target_wid,
                        "app": target_win.app,
                        "title": target_win.title,
                        "target_screen": target_idx,
                        "target_display": {
                            "index": target_idx,
                            "id": target_desc.id,
                            "bounds": {
                                "x": target_desc.x,
                                "y": target_desc.y,
                                "width": target_desc.width,
                                "height": target_desc.height,
                            },
                            "is_primary": target_desc.is_primary,
                            "scale": target_desc.scale,
                        },
                        "moved_to": { "x": plan.target_x, "y": plan.target_y },
                        "maximized": want_maximize,
                    });
                    if let (Some(rw), Some(rh)) = (plan.resize_width, plan.resize_height) {
                        val["resized_to"] = json!({ "width": rw, "height": rh });
                    }
                    determinism::annotate_delivery_stop_loss(&mut val, None);
                    return Ok(attach_post_action_observation(val, args, adapter_ref, ctx, 300));
                }
                _ => {}
            }

            let mut val = match action {
                "minimize" => minimize::execute(
                    AppArgs {
                        app: app.map(String::from),
                        window_id: window_id.map(String::from),
                    },
                    adapter_ref,
                    make_policy(),
                ),
                "maximize" => maximize::execute(
                    AppArgs {
                        app: app.map(String::from),
                        window_id: window_id.map(String::from),
                    },
                    adapter_ref,
                    make_policy(),
                ),
                "restore" => restore::execute(
                    AppArgs {
                        app: app.map(String::from),
                        window_id: window_id.map(String::from),
                    },
                    adapter_ref,
                    make_policy(),
                ),
                "move" => {
                    let x = args.get("x").and_then(|v| v.as_f64()).context("desktop_window action='move' requires numeric 'x'")?;
                    let y = args.get("y").and_then(|v| v.as_f64()).context("desktop_window action='move' requires numeric 'y'")?;
                    move_window::execute(
                        MoveWindowArgs {
                            app: app.map(String::from),
                            window_id: window_id.map(String::from),
                            x,
                            y,
                        },
                        adapter_ref,
                        make_policy(),
                    )
                }
                "resize" => {
                    let width = args.get("width").and_then(|v| v.as_f64()).context("desktop_window action='resize' requires numeric 'width'")?;
                    let height = args.get("height").and_then(|v| v.as_f64()).context("desktop_window action='resize' requires numeric 'height'")?;
                    resize_window::execute(
                        ResizeWindowArgs {
                            app: app.map(String::from),
                            window_id: window_id.map(String::from),
                            width,
                            height,
                        },
                        adapter_ref,
                        make_policy(),
                    )
                }
                other => bail!("Unsupported desktop_window action '{}'", other),
            }
            .map_err(map_err)?;

            if !val.is_object() {
                val = json!({ "action_result": val });
            }
            determinism::annotate_delivery_stop_loss(&mut val, None);
            if let Some(obj) = val.as_object_mut() {
                obj.insert("window_action".into(), json!(action));
            }
            Ok(attach_post_action_observation(val, args, adapter_ref, ctx, 300))
        }
        "desktop_notifications" => {
            let action = args
                .get("action")
                .and_then(|v| v.as_str())
                .context("missing 'action'")?;
            let notif_headed = args
                .get("headed")
                .and_then(|v| v.as_bool())
                .unwrap_or(action != "list");
            let notif_ctx = agent_desktop_core::context::CommandContext::default().with_headed(notif_headed);
            let mut val = match action {
                "list" => list_notifications::execute(
                    ListNotificationsArgs {
                        app: app.map(String::from),
                        text: args.get("text").and_then(|v| v.as_str()).map(String::from),
                        limit: args.get("limit").and_then(|v| v.as_u64()).map(|n| n as usize),
                    },
                    adapter_ref,
                    &notif_ctx,
                ),
                "action" => {
                    let index = args
                        .get("index")
                        .and_then(|v| v.as_u64())
                        .context("desktop_notifications action='action' requires 'index'")?
                        as usize;
                    let action_name = args
                        .get("action_name")
                        .or_else(|| args.get("notification_action"))
                        .and_then(|v| v.as_str())
                        .context("desktop_notifications action='action' requires 'action_name'")?
                        .to_string();
                    notification_action::execute(
                        NotificationActionArgs {
                            index,
                            action: action_name,
                            expected_app: args.get("expected_app").and_then(|v| v.as_str()).map(String::from),
                            expected_title: args.get("expected_title").and_then(|v| v.as_str()).map(String::from),
                        },
                        adapter_ref,
                        &notif_ctx,
                    )
                }
                "dismiss" => {
                    let index = args
                        .get("index")
                        .and_then(|v| v.as_u64())
                        .context("desktop_notifications action='dismiss' requires 'index'")?
                        as usize;
                    dismiss_notification::execute(
                        DismissNotificationArgs {
                            index,
                            app: app.map(String::from),
                            expected_app: args.get("expected_app").and_then(|v| v.as_str()).map(String::from),
                            expected_title: args.get("expected_title").and_then(|v| v.as_str()).map(String::from),
                        },
                        adapter_ref,
                        &notif_ctx,
                    )
                }
                "dismiss_all" => dismiss_all_notifications::execute(
                    DismissAllNotificationsArgs {
                        app: app.map(String::from),
                    },
                    adapter_ref,
                    &notif_ctx,
                ),
                other => bail!("Unsupported desktop_notifications action '{}'", other),
            }
            .map_err(map_err)?;

            if !val.is_object() {
                val = json!({ "action_result": val });
            }
            determinism::annotate_delivery_stop_loss(&mut val, None);
            Ok(val)
        }
        other => bail!("Unknown desktop tool: {}", other),
    }
}

#[cfg(feature = "embedded")]
fn exec_embedded_sync(tool: &str, args: &Value) -> Result<String> {
    use agent_desktop_core::{adapter::PlatformAdapter, context::CommandContext};

    // Ensure process-wide COM MTA + DPI + private-file backend are initialized before UIA calls.
    init_desktop_runtime()?;

    #[cfg(target_os = "windows")]
    let adapter = agent_desktop_windows::WindowsAdapter::new();
    #[cfg(target_os = "macos")]
    let adapter = agent_desktop_macos::MacOSAdapter::new();
    #[cfg(target_os = "linux")]
    let adapter = agent_desktop_linux::LinuxAdapter::new();

    let headed = args.get("headed").and_then(|v| v.as_bool()).unwrap_or(false);
    let ctx = CommandContext::default().with_headed(headed);
    let adapter_ref: &dyn PlatformAdapter = &adapter;

    let val = exec_single_desktop_step(tool, args, adapter_ref, &ctx)?;
    Ok(serde_json::to_string_pretty(&val)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_normalized_grid_coordinates_with_clamping() {
        assert_eq!(map_normalized_point(100.0, 200.0, 800.0, 600.0, 500.0, 500.0), (500.0, 500.0));
        assert_eq!(map_normalized_point(100.0, 200.0, 800.0, 600.0, 0.0, 1000.0), (100.0, 800.0));
        assert_eq!(map_normalized_point(0.0, 0.0, 1000.0, 500.0, -50.0, 1200.0), (0.0, 500.0));
    }

    #[test]
    fn detects_empty_thin_and_rich_snapshots() {
        let mut empty = json!({ "tree": "window 'QQ'" });
        annotate_snapshot_density(&mut empty);
        assert_eq!(empty["tree_status"], "empty");
        assert_eq!(empty["element_count"], 0);
        assert!(empty.get("hint").is_some());

        let mut thin = json!({ "tree": "button 'Close' [@s1234:e1]\nbutton 'Min' [@s1234:e2]" });
        annotate_snapshot_density(&mut thin);
        assert_eq!(thin["tree_status"], "thin");
        assert_eq!(thin["element_count"], 2);
        assert!(thin.get("hint").is_some());

        let mut rich = json!({
            "elements": [
                {"ref": "@s1234:e1"},
                {"ref": "@s1234:e2"},
                {"ref": "@s1234:e3"}
            ]
        });
        annotate_snapshot_density(&mut rich);
        assert_eq!(rich["tree_status"], "rich");
        assert_eq!(rich["element_count"], 3);
        assert!(rich.get("hint").is_none());
    }

    #[test]
    fn frame_hash_is_stable_across_snapshot_ids_and_detects_ui_changes() {
        let a = json!({
            "snapshot_id": "s1111",
            "tree": { "name": "Save", "ref_id": "@s1111:e1", "value": "Draft" }
        });
        let b = json!({
            "snapshot_id": "s9999",
            "tree": { "name": "Save", "ref_id": "@s9999:e1", "value": "Draft" }
        });
        let c = json!({
            "snapshot_id": "s9999",
            "tree": { "name": "Save", "ref_id": "@s9999:e1", "value": "Saved!" }
        });
        assert_eq!(compute_frame_hash(&a), compute_frame_hash(&b));
        assert_ne!(compute_frame_hash(&b), compute_frame_hash(&c));
        assert!(tree_contains_text(&c, "saved!"));
        assert!(!tree_contains_text(&c, "s9999"));
    }

    #[test]
    fn desktop_schemas_expose_all_19_tools() {
        let schemas = desktop_tool_schemas();
        assert_eq!(schemas.len(), 19);
        for name in [
            "desktop_snapshot",
            "desktop_find",
            "desktop_click",
            "desktop_type",
            "desktop_press",
            "desktop_screenshot",
            "desktop_click_at",
            "desktop_scroll_at",
            "desktop_drag",
            "desktop_input_paste",
            "desktop_wait_for",
            "desktop_batch",
            "desktop_list_windows",
            "desktop_list_apps",
            "desktop_focus_window",
            "desktop_close_app",
            "desktop_control",
            "desktop_window",
            "desktop_notifications",
        ] {
            assert!(is_desktop_tool(name), "missing tool {}", name);
        }
    }

    #[test]
    fn normalize_key_combo_maps_cross_platform_aliases() {
        assert_eq!(normalize_key_combo("Control+Return"), "Ctrl+Enter");
        assert_eq!(normalize_key_combo("Win+R"), "Meta+R");
        assert_eq!(normalize_key_combo("Option+Esc"), "Alt+Escape");
        assert_eq!(normalize_key_combo("Shift+PgDn"), "Shift+PageDown");
        assert_eq!(normalize_key_combo("Ctrl+Bs"), "Ctrl+Backspace");
        assert_eq!(normalize_key_combo("Spacebar"), "Space");
    }

    #[test]
    fn enrich_row_context_attaches_row_text_and_nearby_actions() {
        let mut snap = json!({
            "tree": {
                "role": "List",
                "children": [
                    {
                        "role": "ListItem",
                        "children": [
                            { "role": "StaticText", "name": "Order #1024" },
                            { "ref_id": "@s1:e1", "role": "Button", "name": "View" },
                            { "ref_id": "@s1:e2", "role": "Button", "name": "Cancel" }
                        ]
                    }
                ]
            }
        });
        enrich_row_context(&mut snap);
        let btn = &snap["tree"]["children"][0]["children"][1];
        assert!(btn["row_text"].as_str().unwrap_or("").contains("Order #1024"));
        let nearby = btn["nearby_actions"].as_array().unwrap();
        assert_eq!(nearby.len(), 1);
        assert_eq!(nearby[0]["ref_id"], "@s1:e2");
    }

    #[test]
    fn frame_hash_ignores_volatile_clock_ticks() {
        let a = json!({ "tree": { "role": "Window", "children": [{ "role": "Text", "name": "12:34:56" }] } });
        let b = json!({ "tree": { "role": "Window", "children": [{ "role": "Text", "name": "12:34:57" }] } });
        assert_eq!(compute_frame_hash(&a), compute_frame_hash(&b));
    }

    #[test]
    fn apply_snapshot_limits_truncates_text_and_caps_nodes() {
        let long_text = "a".repeat(80);
        let mut children = Vec::new();
        for i in 0..15 {
            children.push(json!({
                "ref_id": format!("@s1:e{}", i + 1),
                "role": "Button",
                "name": format!("{}-{}", i, long_text)
            }));
        }
        let mut snap = json!({
            "snapshot_id": "s1",
            "tree": {
                "role": "Window",
                "children": children
            }
        });
        apply_snapshot_limits(&mut snap, 20, 10);
        assert_eq!(snap["truncated"], true);
        assert_eq!(snap["returned_nodes"], 10);
        assert_eq!(snap["omitted_nodes"], 6);
        assert!(snap["text_truncated_fields"].as_u64().unwrap() >= 9);
        let kept = snap["tree"]["children"].as_array().unwrap();
        assert_eq!(kept.len(), 9);
        let first_name = kept[0]["name"].as_str().unwrap();
        assert_eq!(first_name.chars().count(), 20);
        assert!(first_name.ends_with('…'));
    }

    #[test]
    fn validate_batch_step_supports_if_text_repeat_until_and_extract() {
        let step_if = json!({
            "action": "click_text",
            "text": "Confirm",
            "if_text": "Dialog"
        });
        let p = validate_batch_step(&step_if, 0, true).unwrap();
        assert_eq!(p["if_text"], "Dialog");

        let step_repeat = json!({
            "action": "repeat_until",
            "repeat_until": { "until_text": "Done", "max_attempts": 4, "interval_ms": 100 },
            "steps": [
                { "action": "scroll_at", "x": 500, "y": 500, "direction": "down" }
            ]
        });
        let pr = validate_batch_step(&step_repeat, 1, true).unwrap();
        assert_eq!(pr["repeat_until"], true);
        assert_eq!(pr["sub_steps"].as_array().unwrap().len(), 1);

        let nested = json!({
            "action": "repeat_until",
            "repeat_until": { "until_text": "Done" },
            "steps": [
                { "action": "repeat_until", "repeat_until": { "until_text": "Inner" }, "steps": [{ "action": "wait" }] }
            ]
        });
        assert!(validate_batch_step(&nested, 2, true).is_err());

        let too_many = json!({
            "action": "wait",
            "repeat_until": { "until_text": "Done", "max_attempts": 99 }
        });
        assert!(validate_batch_step(&too_many, 3, true).is_err());

        let bad_extract = json!({ "action": "extract", "property": "invalid_prop" });
        assert!(validate_batch_step(&bad_extract, 4, true).is_err());

        let ok_extract = json!({ "action": "extract", "role": "StaticText", "property": "text", "limit": 5, "as": "labels" });
        let pe = validate_batch_step(&ok_extract, 5, true).unwrap();
        assert_eq!(pe["extract_as"], "labels");
    }

    #[test]
    fn extract_from_snapshot_filters_and_redacts_passwords() {
        let snap = json!({
            "frame_hash": "hash1",
            "tree": {
                "role": "Window",
                "children": [
                    { "ref_id": "@s1:e1", "role": "StaticText", "name": "Order #1001" },
                    { "ref_id": "@s1:e2", "role": "StaticText", "name": "Order #1002" },
                    { "ref_id": "@s1:e3", "role": "AXSecureTextField", "name": "Password", "value": "secret123" }
                ]
            }
        });
        let extracted = extract_from_snapshot(
            &snap,
            &json!({ "role": "StaticText", "text": "Order", "property": "text", "limit": 10 }),
        )
        .unwrap();
        assert_eq!(extracted["count"], 2);
        assert_eq!(extracted["values"], json!(["Order #1001", "Order #1002"]));

        let pw_extracted = extract_from_snapshot(
            &snap,
            &json!({ "role": "AXSecureTextField", "property": "value" }),
        )
        .unwrap();
        assert_eq!(pw_extracted["count"], 1);
        assert_eq!(pw_extracted["values"][0], determinism::REDACTED_PLACEHOLDER);
        assert_eq!(pw_extracted["matches"][0]["value_redacted"], true);

        assert!(repeat_condition_met(&json!({ "until_text": "Order #1001" }), &snap, Some("hash1")));
        assert!(!repeat_condition_met(&json!({ "until_frame_changed": true }), &snap, Some("hash1")));
        assert!(repeat_condition_met(&json!({ "until_frame_changed": true }), &snap, Some("hash0")));
    }

    #[test]
    fn desktop_window_schema_exposes_virtual_display_actions_and_params() {
        let schemas = desktop_tool_schemas();
        if let Some(win_schema) = schemas.iter().find(|s| s["name"] == "desktop_window") {
            let actions = win_schema["inputSchema"]["properties"]["action"]["enum"]
                .as_array()
                .expect("desktop_window action enum");
            for expected in ["move_to_display", "vdd_status", "vdd_enable", "vdd_disable"] {
                assert!(
                    actions.iter().any(|v| v.as_str() == Some(expected)),
                    "missing desktop_window action '{}'",
                    expected
                );
            }
            let props = win_schema["inputSchema"]["properties"].as_object().unwrap();
            for key in ["screen", "virtual_display", "maximize", "device_id"] {
                assert!(props.contains_key(key), "missing desktop_window param '{}'", key);
            }
        }
    }

    #[test]
    fn android_schema_exposes_held_drag_seq_and_sensitive_params() {
        let schemas = desktop_tool_schemas();
        let find_props = |name: &str| {
            schemas
                .iter()
                .find(|s| s["name"] == name)
                .unwrap_or_else(|| panic!("missing tool schema '{}'", name))["inputSchema"]["properties"]
                .as_object()
                .unwrap()
                .clone()
        };

        let click_props = find_props("desktop_click");
        assert!(click_props.contains_key("seq"), "desktop_click missing seq");

        let type_props = find_props("desktop_type");
        assert!(type_props.contains_key("seq"), "desktop_type missing seq");
        assert!(type_props.contains_key("sensitive"), "desktop_type missing sensitive");

        let paste_props = find_props("desktop_input_paste");
        assert!(paste_props.contains_key("seq"), "desktop_input_paste missing seq");
        assert!(paste_props.contains_key("sensitive"), "desktop_input_paste missing sensitive");

        for tool in ["desktop_scroll_at", "desktop_drag"] {
            let props = find_props(tool);
            assert!(props.contains_key("mode"), "{} missing mode", tool);
            assert!(props.contains_key("hold_end_ms"), "{} missing hold_end_ms", tool);
            let mode_enum = props["mode"]["enum"].as_array().unwrap();
            assert!(mode_enum.iter().any(|v| v.as_str() == Some("held_drag")));
        }

        let batch_step_props = find_props("desktop_batch")["steps"]["items"]["properties"]
            .as_object()
            .unwrap()
            .clone();
        for key in ["seq", "mode", "hold_end_ms", "sensitive"] {
            assert!(batch_step_props.contains_key(key), "desktop_batch step missing '{}'", key);
        }
    }
}
