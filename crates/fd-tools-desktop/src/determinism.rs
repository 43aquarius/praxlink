use anyhow::{bail, Result};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Mutex, OnceLock};

use crate::guard;

pub const MAX_CACHED_SNAPSHOTS: usize = 16;
pub const MAX_INVALIDATED_SNAPSHOTS: usize = 64;
pub const REDACTED_PLACEHOLDER: &str = "[REDACTED]";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ElementFingerprint {
    pub ref_id: String,
    pub snapshot_id: String,
    pub role: String,
    pub name: String,
    pub description: String,
    pub row_text: String,
    pub is_password: bool,
    pub disabled: bool,
}

#[derive(Debug, Default)]
struct SnapshotRegistry {
    order: VecDeque<String>,
    snapshots: HashMap<String, HashMap<String, ElementFingerprint>>,
    invalidated_order: VecDeque<String>,
    invalidated: HashSet<String>,
}

impl SnapshotRegistry {
    fn record_snapshot_map(
        &mut self,
        snapshot_id: String,
        entries: HashMap<String, ElementFingerprint>,
    ) {
        if snapshot_id.is_empty() || entries.is_empty() {
            return;
        }
        if let Some(pos) = self.order.iter().position(|id| id == &snapshot_id) {
            self.order.remove(pos);
        }
        self.order.push_back(snapshot_id.clone());
        self.snapshots.insert(snapshot_id, entries);

        while self.order.len() > MAX_CACHED_SNAPSHOTS {
            if let Some(oldest) = self.order.pop_front() {
                self.snapshots.remove(&oldest);
            }
        }
    }

    fn lookup(&self, ref_id: &str) -> Option<ElementFingerprint> {
        if let Some(snap_id) = extract_snapshot_id(ref_id) {
            if let Some(map) = self.snapshots.get(snap_id) {
                if let Some(fp) = map.get(ref_id) {
                    return Some(fp.clone());
                }
            }
        }
        for snap_id in self.order.iter().rev() {
            if let Some(map) = self.snapshots.get(snap_id) {
                if let Some(fp) = map.get(ref_id) {
                    return Some(fp.clone());
                }
            }
        }
        None
    }

    fn invalidate(&mut self, snapshot_id: &str) {
        let id = snapshot_id.trim();
        if id.is_empty() {
            return;
        }
        if self.invalidated.insert(id.to_string()) {
            self.invalidated_order.push_back(id.to_string());
            while self.invalidated_order.len() > MAX_INVALIDATED_SNAPSHOTS {
                if let Some(oldest) = self.invalidated_order.pop_front() {
                    self.invalidated.remove(&oldest);
                }
            }
        }
    }

    fn is_invalidated(&self, snapshot_id: &str) -> bool {
        self.invalidated.contains(snapshot_id.trim())
    }
}

fn registry() -> &'static Mutex<SnapshotRegistry> {
    static REGISTRY: OnceLock<Mutex<SnapshotRegistry>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(SnapshotRegistry::default()))
}

/// Extract snapshot ID from a `@<snapshot_id>:eN` ref.
pub fn extract_snapshot_id(ref_id: &str) -> Option<&str> {
    let rest = ref_id.trim().strip_prefix('@')?;
    let (snap, elem) = rest.split_once(':')?;
    if snap.is_empty() || elem.is_empty() {
        return None;
    }
    Some(snap)
}

fn collect_fingerprints(
    v: &Value,
    default_snap: Option<&str>,
    out: &mut HashMap<String, HashMap<String, ElementFingerprint>>,
) {
    match v {
        Value::Array(arr) => {
            for item in arr {
                collect_fingerprints(item, default_snap, out);
            }
        }
        Value::Object(map) => {
            if let Some(ref_id) = map
                .get("ref_id")
                .or_else(|| map.get("ref"))
                .and_then(|x| x.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let snap_id = extract_snapshot_id(ref_id)
                    .or(default_snap)
                    .unwrap_or("")
                    .to_string();
                if !snap_id.is_empty() {
                    let role = map
                        .get("role")
                        .and_then(|x| x.as_str())
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    let name = map
                        .get("name")
                        .or_else(|| map.get("text"))
                        .or_else(|| map.get("title"))
                        .and_then(|x| x.as_str())
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    let description = map
                        .get("description")
                        .and_then(|x| x.as_str())
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    let row_text = map
                        .get("row_text")
                        .and_then(|x| x.as_str())
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    let fp = ElementFingerprint {
                        ref_id: ref_id.to_string(),
                        snapshot_id: snap_id.clone(),
                        role,
                        name,
                        description,
                        row_text,
                        is_password: guard::node_is_password(map),
                        disabled: guard::node_is_disabled(map),
                    };
                    out.entry(snap_id).or_default().insert(ref_id.to_string(), fp);
                }
            }
            for key in ["tree", "children", "matches", "elements"] {
                if let Some(child) = map.get(key) {
                    collect_fingerprints(child, default_snap, out);
                }
            }
        }
        _ => {}
    }
}

/// Record element fingerprints from a `desktop_snapshot` or `desktop_find` payload into the 16-snapshot LRU cache.
pub fn record_snapshot(val: &Value) {
    let default_snap = val
        .get("snapshot_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let mut grouped: HashMap<String, HashMap<String, ElementFingerprint>> = HashMap::new();
    collect_fingerprints(val, default_snap, &mut grouped);
    if grouped.is_empty() {
        return;
    }
    if let Ok(mut reg) = registry().lock() {
        for (snap_id, entries) in grouped {
            reg.record_snapshot_map(snap_id, entries);
        }
    }
}

pub fn lookup_fingerprint(ref_id: &str) -> Option<ElementFingerprint> {
    registry().lock().ok()?.lookup(ref_id)
}

pub fn invalidate_snapshot(snapshot_id: &str) {
    if let Ok(mut reg) = registry().lock() {
        reg.invalidate(snapshot_id);
    }
}

pub fn invalidate_snapshot_for_ref(ref_id: &str) {
    if let Some(snap_id) = extract_snapshot_id(ref_id) {
        invalidate_snapshot(snap_id);
    }
}

pub fn is_snapshot_invalidated(snapshot_id: &str) -> bool {
    registry()
        .lock()
        .map(|reg| reg.is_invalidated(snapshot_id))
        .unwrap_or(false)
}

pub fn ensure_ref_not_invalidated(ref_id: &str) -> Result<()> {
    if let Some(snap_id) = extract_snapshot_id(ref_id) {
        if is_snapshot_invalidated(snap_id) {
            bail!(
                "[STALE_SNAPSHOT] Snapshot '@{}' was invalidated after an uncertain delivery. Do NOT reuse stale refs; call desktop_snapshot to inspect current UI state first.",
                snap_id
            );
        }
    }
    Ok(())
}

/// Scrub sensitive plaintext values and selections on password/secure fields in-place.
/// Returns the number of password nodes redacted.
pub fn redact_password_values(val: &mut Value) -> usize {
    fn walk(v: &mut Value) -> usize {
        match v {
            Value::Array(arr) => arr.iter_mut().map(walk).sum(),
            Value::Object(map) => {
                let mut count = 0;
                if guard::node_is_password(map) {
                    let mut touched = false;
                    for key in ["value", "text", "selected_text", "selection"] {
                        if let Some(slot) = map.get_mut(key) {
                            let should_redact = match slot {
                                Value::String(s) => !s.is_empty() && s != REDACTED_PLACEHOLDER,
                                Value::Null => false,
                                _ => true,
                            };
                            if should_redact {
                                *slot = json!(REDACTED_PLACEHOLDER);
                                touched = true;
                            }
                        }
                    }
                    if touched {
                        map.insert("value_redacted".into(), json!(true));
                        count += 1;
                    }
                }
                for (k, child) in map.iter_mut() {
                    if matches!(k.as_str(), "tree" | "children" | "matches" | "elements" | "post_snapshot" | "snapshot") {
                        count += walk(child);
                    }
                }
                count
            }
            _ => 0,
        }
    }
    walk(val)
}

/// Redact `desktop_control(action="get")` output when querying a password field's text/value.
pub fn redact_get_response_if_password(val: &mut Value, is_password: bool) {
    if !is_password {
        return;
    }
    let Some(obj) = val.as_object_mut() else {
        return;
    };
    let prop = obj
        .get("property")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if matches!(prop, "value" | "text") {
        if let Some(slot) = obj.get_mut("value") {
            if !slot.is_null() {
                *slot = json!(REDACTED_PLACEHOLDER);
                obj.insert("value_redacted".into(), json!(true));
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeliveryAssessment {
    pub delivery: String,
    pub retry: String,
    pub stop_loss_required: bool,
}

/// Inspect a command response JSON for `agent-desktop`'s `disposition: { delivery, retry }`.
pub fn assess_response_delivery(val: &Value) -> Option<DeliveryAssessment> {
    let disp = val.get("disposition")?.as_object()?;
    let delivery = disp.get("delivery")?.as_str()?.to_string();
    let retry = disp
        .get("retry")
        .and_then(|v| v.as_str())
        .unwrap_or("unknown")
        .to_string();
    let stop_loss_required = delivery == "delivery_uncertain";
    Some(DeliveryAssessment {
        delivery,
        retry,
        stop_loss_required,
    })
}

/// If a command response indicates uncertain delivery, invalidate the ref's snapshot
/// and attach explicit stop-loss fields warning the agent against blind retry.
pub fn annotate_delivery_stop_loss(val: &mut Value, ref_id: Option<&str>) {
    let Some(assessment) = assess_response_delivery(val) else {
        return;
    };
    if assessment.stop_loss_required {
        if let Some(r) = ref_id {
            invalidate_snapshot_for_ref(r);
        }
        if let Some(obj) = val.as_object_mut() {
            obj.insert("retry_safe".into(), json!(false));
            obj.insert(
                "delivery_warning".into(),
                json!(
                    "Delivery outcome is uncertain (retry=unsafe). The action may already have taken effect. Do NOT blindly retry; call desktop_snapshot or desktop_screenshot to inspect live state first."
                ),
            );
        }
    }
}

/// Detects runaway loops or stalled UI states inside `desktop_batch`.
#[derive(Debug, Clone)]
pub struct BatchLoopGuard {
    pub max_consecutive_no_change: usize,
    pub max_same_hash_repeats: usize,
    consecutive_no_change: usize,
    hash_counts: HashMap<String, usize>,
}

impl Default for BatchLoopGuard {
    fn default() -> Self {
        Self {
            max_consecutive_no_change: 3,
            max_same_hash_repeats: 3,
            consecutive_no_change: 0,
            hash_counts: HashMap::new(),
        }
    }
}

impl BatchLoopGuard {
    pub fn record_step(
        &mut self,
        step_index: usize,
        action: &str,
        effect: Option<&str>,
        post_frame_hash: Option<&str>,
    ) -> Result<()> {
        match effect {
            Some("no_change") => {
                self.consecutive_no_change += 1;
                if self.consecutive_no_change >= self.max_consecutive_no_change {
                    bail!(
                        "[BATCH_LOOP_DETECTED] Halted at step[{}] ({}): {} consecutive actions produced no UI change (effect=no_change). Re-inspect the screen with desktop_snapshot or desktop_screenshot before continuing.",
                        step_index,
                        action,
                        self.consecutive_no_change
                    );
                }
            }
            Some("ui_changed") => {
                self.consecutive_no_change = 0;
            }
            _ => {}
        }

        if let Some(h) = post_frame_hash.map(str::trim).filter(|s| !s.is_empty()) {
            let count = self.hash_counts.entry(h.to_string()).or_insert(0);
            *count += 1;
            if *count >= self.max_same_hash_repeats {
                bail!(
                    "[BATCH_LOOP_DETECTED] Halted at step[{}] ({}): UI returned to the same frame_hash '{}' {} times. Breaking potential loop; inspect live UI before retrying.",
                    step_index,
                    action,
                    h,
                    *count
                );
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_password_values_and_get_response() {
        let mut snap = json!({
            "snapshot_id": "s_pw1",
            "tree": {
                "role": "Window",
                "children": [
                    {
                        "ref_id": "@s_pw1:e1",
                        "role": "AXSecureTextField",
                        "name": "Password",
                        "value": "s3cr3t!",
                        "selected_text": "3cr"
                    },
                    {
                        "ref_id": "@s_pw1:e2",
                        "role": "TextField",
                        "name": "Username",
                        "value": "alice"
                    },
                    {
                        "ref_id": "@s_pw1:e3",
                        "role": "Edit",
                        "states": ["protected"],
                        "text": "pin1234"
                    }
                ]
            }
        });
        let redacted = redact_password_values(&mut snap);
        assert_eq!(redacted, 2);
        let children = snap["tree"]["children"].as_array().unwrap();
        assert_eq!(children[0]["value"], REDACTED_PLACEHOLDER);
        assert_eq!(children[0]["selected_text"], REDACTED_PLACEHOLDER);
        assert_eq!(children[0]["value_redacted"], true);
        assert_eq!(children[1]["value"], "alice");
        assert_eq!(children[2]["text"], REDACTED_PLACEHOLDER);

        let mut get_res = json!({ "property": "value", "ref": "@s_pw1:e1", "value": "s3cr3t!" });
        redact_get_response_if_password(&mut get_res, true);
        assert_eq!(get_res["value"], REDACTED_PLACEHOLDER);
        assert_eq!(get_res["value_redacted"], true);
    }

    #[test]
    fn snapshot_registry_enforces_lru_16_and_invalidation_64() {
        let mut reg = SnapshotRegistry::default();
        for i in 0..20 {
            let sid = format!("s{i}");
            let rid = format!("@{sid}:e1");
            let mut m = HashMap::new();
            m.insert(
                rid.clone(),
                ElementFingerprint {
                    ref_id: rid,
                    snapshot_id: sid.clone(),
                    role: "Button".into(),
                    name: format!("Btn {i}"),
                    ..Default::default()
                },
            );
            reg.record_snapshot_map(sid, m);
        }
        assert_eq!(reg.snapshots.len(), MAX_CACHED_SNAPSHOTS);
        assert!(reg.lookup("@s0:e1").is_none());
        assert!(reg.lookup("@s3:e1").is_none());
        assert_eq!(reg.lookup("@s4:e1").unwrap().name, "Btn 4");
        assert_eq!(reg.lookup("@s19:e1").unwrap().name, "Btn 19");

        for i in 0..70 {
            reg.invalidate(&format!("inv{i}"));
        }
        assert_eq!(reg.invalidated.len(), MAX_INVALIDATED_SNAPSHOTS);
        assert!(!reg.is_invalidated("inv0"));
        assert!(reg.is_invalidated("inv69"));
    }

    #[test]
    fn delivery_stop_loss_invalidates_ref_and_marks_unsafe() {
        let mut resp = json!({
            "disposition": {
                "delivery": "delivery_uncertain",
                "retry": "unsafe"
            }
        });
        annotate_delivery_stop_loss(&mut resp, Some("@s_uncertain_test:e7"));
        assert_eq!(resp["retry_safe"], false);
        assert!(resp["delivery_warning"].as_str().unwrap().contains("Do NOT blindly retry"));
        assert!(is_snapshot_invalidated("s_uncertain_test"));
        assert!(ensure_ref_not_invalidated("@s_uncertain_test:e7").is_err());
    }

    #[test]
    fn batch_loop_guard_breaks_stalls_and_cycles() {
        let mut g = BatchLoopGuard::default();
        assert!(g.record_step(0, "click", Some("no_change"), Some("h1")).is_ok());
        assert!(g.record_step(1, "click", Some("no_change"), Some("h2")).is_ok());
        let err = g.record_step(2, "click", Some("no_change"), Some("h3")).unwrap_err();
        assert!(err.to_string().contains("[BATCH_LOOP_DETECTED]"));

        let mut g2 = BatchLoopGuard::default();
        assert!(g2.record_step(0, "click", Some("ui_changed"), Some("hA")).is_ok());
        assert!(g2.record_step(1, "click", Some("ui_changed"), Some("hB")).is_ok());
        assert!(g2.record_step(2, "click", Some("ui_changed"), Some("hA")).is_ok());
        let err2 = g2.record_step(3, "click", Some("ui_changed"), Some("hA")).unwrap_err();
        assert!(err2.to_string().contains("[BATCH_LOOP_DETECTED]"));
    }
}
