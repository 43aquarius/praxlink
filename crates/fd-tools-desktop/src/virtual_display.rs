//! Lightweight virtual display detection, Windows PnP VDD management (via built-in
//! PowerShell + `pnputil`, zero extra crates or bundled drivers), display enrichment,
//! and cross-display window placement geometry.

use anyhow::{bail, Result};
use serde_json::{json, Value};

pub const MTT_VDD_REPO_URL: &str = "https://github.com/VirtualDrivers/Virtual-Display-Driver";

const VIRTUAL_DISPLAY_KEYWORDS: &[&str] = &[
    "virtual display",
    "virtual monitor",
    "iddsampledriver",
    "iddcx",
    "mikethetech",
    "mtt vdd",
    "mtt virtual",
    "mttvdd",
    "virtualdrivers",
    "parsec virtual",
    "parsecvda",
    "spacedesk",
    "amyuni",
    "usbmmidd",
    "indirect display",
    "dummy display",
    "luminoncore",
    "vdd by mike",
    "rustdesk virtual",
    "sunshine virtual",
    "apollo virtual",
    "sudosource",
    "sudovda",
    "headless display",
];

const VIRTUAL_INSTANCE_PREFIXES: &[&str] = &[
    "root\\mttvdd",
    "root\\iddsampledriver",
    "root\\virtualdisplay",
    "root\\parsecvda",
    "root\\sudovda",
    "root\\usbmmidd",
    "root\\spacedesk",
    "root\\vdd",
    "swd\\driverenum\\mttvdd",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VddDevice {
    pub friendly_name: String,
    pub instance_id: String,
    pub status: String,
    pub manufacturer: String,
    pub enabled: bool,
    pub problem_code: Option<u32>,
}

impl VddDevice {
    pub fn to_json(&self) -> Value {
        json!({
            "friendly_name": self.friendly_name,
            "instance_id": self.instance_id,
            "status": self.status,
            "manufacturer": self.manufacturer,
            "enabled": self.enabled,
            "problem_code": self.problem_code,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VddStatus {
    pub platform: String,
    pub supported: bool,
    pub installed: bool,
    pub enabled: bool,
    pub devices: Vec<VddDevice>,
    pub error: Option<String>,
}

impl VddStatus {
    pub fn to_json(&self) -> Value {
        let mut obj = json!({
            "platform": self.platform,
            "supported": self.supported,
            "installed": self.installed,
            "enabled": self.enabled,
            "device_count": self.devices.len(),
            "devices": self.devices.iter().map(VddDevice::to_json).collect::<Vec<_>>(),
        });
        if let Some(ref err) = self.error {
            obj["error"] = json!(err);
        }
        if !self.supported {
            obj["note"] = json!(
                "Windows PnP virtual display driver management (pnputil / IddCx) is only available on Windows nodes; macOS and Linux nodes still support virtual_display=true and move_to_display across any active secondary/virtual monitor."
            );
        } else if !self.installed {
            obj["install_hint"] = install_hint_json();
        }
        obj
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct DisplayDescriptor {
    pub id: String,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub is_primary: bool,
    pub scale: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MoveToDisplayPlan {
    pub target_x: f64,
    pub target_y: f64,
    pub resize_width: Option<f64>,
    pub resize_height: Option<f64>,
}

pub fn install_hint_json() -> Value {
    json!({
        "driver": "Virtual Display Driver (MTT VDD / IddCx)",
        "url": MTT_VDD_REPO_URL,
        "summary": "No Windows virtual display driver detected. Install Virtual-Display-Driver on demand (zero bundled binaries in PraxLink), then call desktop_window(action='vdd_enable').",
    })
}

pub fn is_virtual_display_text(text: &str) -> bool {
    let lower = text.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
    VIRTUAL_DISPLAY_KEYWORDS.iter().any(|kw| lower.contains(kw))
}

pub fn is_virtual_display_adapter(
    friendly_name: &str,
    instance_id: &str,
    manufacturer: &str,
) -> bool {
    if is_virtual_display_text(friendly_name) || is_virtual_display_text(manufacturer) {
        return true;
    }
    let inst_lower = instance_id.trim().to_ascii_lowercase();
    if inst_lower.is_empty() {
        return false;
    }
    VIRTUAL_INSTANCE_PREFIXES
        .iter()
        .any(|prefix| inst_lower.starts_with(prefix))
        || VIRTUAL_DISPLAY_KEYWORDS
            .iter()
            .any(|kw| inst_lower.contains(kw))
}

/// Strictly validate a Windows PnP InstanceId before passing it to `pnputil`.
pub fn validate_pnp_instance_id(instance_id: &str) -> Result<()> {
    let trimmed = instance_id.trim();
    if trimmed.is_empty() || trimmed.len() > 256 {
        bail!("Invalid PnP device instance ID length");
    }
    if trimmed.starts_with('-') || trimmed.starts_with('/') {
        bail!("PnP device instance ID must not start with '-' or '/'");
    }
    let valid_chars = trimmed.chars().all(|c| {
        c.is_ascii_alphanumeric()
            || matches!(c, '\\' | '_' | '-' | '&' | '.' | '{' | '}' | ':' | '#')
    });
    if !valid_chars {
        bail!(
            "PnP device instance ID '{}' contains disallowed characters",
            trimmed
        );
    }
    Ok(())
}

fn parse_problem_code(val: Option<&Value>) -> Option<u32> {
    let v = val?;
    if let Some(n) = v.as_u64() {
        return u32::try_from(n).ok();
    }
    if let Some(s) = v.as_str() {
        let t = s.trim();
        if let Ok(code) = t.parse::<u32>() {
            return Some(code);
        }
        if t.eq_ignore_ascii_case("CM_PROB_DISABLED") {
            return Some(22);
        }
        if t.eq_ignore_ascii_case("CM_PROB_NONE") {
            return Some(0);
        }
    }
    None
}

/// Parse JSON output from PowerShell `Get-PnpDevice -Class Display | Select-Object ... | ConvertTo-Json`
/// and return only recognized virtual display adapters.
pub fn parse_windows_pnp_devices_json(raw: &str) -> Result<Vec<VddDevice>> {
    let cleaned = raw.trim().trim_start_matches('\u{feff}').trim();
    if cleaned.is_empty() {
        return Ok(Vec::new());
    }
    let parsed: Value = serde_json::from_str(cleaned)?;
    let items: Vec<&Value> = match &parsed {
        Value::Array(arr) => arr.iter().collect(),
        Value::Object(_) => vec![&parsed],
        Value::Null => Vec::new(),
        _ => bail!("Unexpected JSON shape from Get-PnpDevice"),
    };

    let mut out = Vec::new();
    for item in items {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let friendly_name = obj
            .get("FriendlyName")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let instance_id = obj
            .get("InstanceId")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let status = obj
            .get("Status")
            .and_then(|v| v.as_str())
            .unwrap_or("Unknown")
            .trim()
            .to_string();
        let manufacturer = obj
            .get("Manufacturer")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();

        if instance_id.is_empty()
            || !is_virtual_display_adapter(&friendly_name, &instance_id, &manufacturer)
        {
            continue;
        }

        let problem_code = parse_problem_code(obj.get("Problem"));
        let enabled = if problem_code == Some(22) {
            false
        } else {
            status.eq_ignore_ascii_case("OK")
        };

        out.push(VddDevice {
            friendly_name,
            instance_id,
            status,
            manufacturer,
            enabled,
            problem_code,
        });
    }
    Ok(out)
}

pub fn is_elevation_error(exit_code: Option<i32>, output: &str) -> bool {
    if exit_code == Some(5) {
        return true;
    }
    let lower = output.to_ascii_lowercase();
    lower.contains("access is denied")
        || lower.contains("0x80070005")
        || lower.contains("administrator")
        || lower.contains("elevated")
        || lower.contains("privilege")
        || output.contains("拒绝访问")
        || output.contains("管理员")
        || output.contains("权限")
}

/// Resolve the best display index for `virtual_display=true` using a 4-tier strategy:
/// 1. Display whose ID explicitly matches virtual display keywords (non-primary preferred).
/// 2. When a Windows VDD is enabled, the last non-primary display.
/// 3. Any non-primary display (covers macOS/Linux virtual or secondary monitors).
/// 4. Clear, actionable error when only a single primary display is active.
pub fn resolve_virtual_display_index(
    displays: &[DisplayDescriptor],
    vdd_status: &VddStatus,
) -> Result<usize> {
    if displays.is_empty() {
        bail!("No active displays detected");
    }

    // Tier 1: explicit virtual display name/ID (prefer non-primary).
    if let Some((idx, _)) = displays
        .iter()
        .enumerate()
        .find(|(_, d)| !d.is_primary && is_virtual_display_text(&d.id))
    {
        return Ok(idx);
    }
    if let Some((idx, _)) = displays
        .iter()
        .enumerate()
        .find(|(_, d)| is_virtual_display_text(&d.id))
    {
        return Ok(idx);
    }

    // Tier 2 & Tier 3: non-primary display (last non-primary is typically the most recently attached VDD).
    if vdd_status.enabled {
        if let Some((idx, _)) = displays.iter().enumerate().rev().find(|(_, d)| !d.is_primary) {
            return Ok(idx);
        }
    }
    if let Some((idx, _)) = displays.iter().enumerate().rev().find(|(_, d)| !d.is_primary) {
        return Ok(idx);
    }

    // Tier 4: only primary display available — return actionable guidance.
    if vdd_status.installed && !vdd_status.enabled {
        bail!(
            "No active virtual or secondary display found (only 1 primary display). A virtual display driver is installed but currently disabled; enable it with desktop_window(action='vdd_enable')."
        );
    }
    if vdd_status.supported && !vdd_status.installed {
        bail!(
            "No virtual or secondary display found (only 1 primary display). Install Virtual-Display-Driver ({}) and enable it with desktop_window(action='vdd_enable').",
            MTT_VDD_REPO_URL
        );
    }
    bail!(
        "No virtual or secondary display found (only {} primary display available).",
        displays.len()
    )
}

/// Enrich `list_displays` output with indices, virtual display flags, recommended virtual screen,
/// and VDD driver summary.
pub fn build_enriched_displays_payload(
    displays: &[DisplayDescriptor],
    vdd_status: &VddStatus,
) -> Value {
    let recommended_virtual_screen = resolve_virtual_display_index(displays, vdd_status).ok();
    let enriched: Vec<Value> = displays
        .iter()
        .enumerate()
        .map(|(idx, d)| {
            let explicit_virtual = is_virtual_display_text(&d.id);
            let is_candidate = recommended_virtual_screen == Some(idx);
            let is_virtual = explicit_virtual || (vdd_status.enabled && is_candidate && !d.is_primary);
            json!({
                "index": idx,
                "id": d.id,
                "bounds": {
                    "x": d.x,
                    "y": d.y,
                    "width": d.width,
                    "height": d.height,
                },
                "is_primary": d.is_primary,
                "scale": d.scale,
                "is_virtual": is_virtual,
                "virtual_candidate": is_candidate,
            })
        })
        .collect();

    json!({
        "displays": enriched,
        "display_count": displays.len(),
        "recommended_virtual_screen": recommended_virtual_screen,
        "vdd": vdd_status.to_json(),
    })
}

/// Compute target top-left position and optional resize dimensions to cleanly place a window
/// inside `target_display` (handling negative multi-monitor coordinates, padding, and oversized windows).
pub fn compute_move_to_display_geometry(
    target_display: &DisplayDescriptor,
    current_window_bounds: Option<(f64, f64, f64, f64)>,
    margin: f64,
) -> MoveToDisplayPlan {
    let safe_margin = margin
        .max(0.0)
        .min((target_display.width * 0.1).max(0.0))
        .min((target_display.height * 0.1).max(0.0));
    let avail_w = (target_display.width - 2.0 * safe_margin).max(1.0);
    let avail_h = (target_display.height - 2.0 * safe_margin).max(1.0);

    if let Some((_, _, ww, wh)) = current_window_bounds {
        if ww > 0.0 && wh > 0.0 {
            let needs_resize = ww > avail_w || wh > avail_h;
            let final_w = if needs_resize {
                ww.min(avail_w).round().max(1.0)
            } else {
                ww
            };
            let final_h = if needs_resize {
                wh.min(avail_h).round().max(1.0)
            } else {
                wh
            };
            let offset_x = ((target_display.width - final_w) / 2.0).max(safe_margin);
            let offset_y = ((target_display.height - final_h) / 2.0).max(safe_margin);
            return MoveToDisplayPlan {
                target_x: (target_display.x + offset_x).round(),
                target_y: (target_display.y + offset_y).round(),
                resize_width: needs_resize.then_some(final_w),
                resize_height: needs_resize.then_some(final_h),
            };
        }
    }

    MoveToDisplayPlan {
        target_x: (target_display.x + safe_margin).round(),
        target_y: (target_display.y + safe_margin).round(),
        resize_width: None,
        resize_height: None,
    }
}

/// Probe virtual display driver status on the current host.
pub fn probe_vdd_status() -> VddStatus {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;

        let script = "$devs = @(Get-PnpDevice -Class Display -ErrorAction SilentlyContinue | Select-Object FriendlyName,InstanceId,Status,Manufacturer,Problem); if ($devs.Count -eq 0) { '[]' } else { $devs | ConvertTo-Json -Depth 3 -Compress }";
        let output = std::process::Command::new("powershell")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-Command",
                script,
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .output();

        match output {
            Ok(out) => {
                let stdout = String::from_utf8_lossy(&out.stdout).to_string();
                let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
                if !out.status.success() && stdout.trim().is_empty() {
                    return VddStatus {
                        platform: "windows".to_string(),
                        supported: true,
                        installed: false,
                        enabled: false,
                        devices: Vec::new(),
                        error: Some(if stderr.is_empty() {
                            format!("PowerShell Get-PnpDevice exited with {:?}", out.status.code())
                        } else {
                            stderr
                        }),
                    };
                }
                match parse_windows_pnp_devices_json(&stdout) {
                    Ok(devices) => {
                        let installed = !devices.is_empty();
                        let enabled = devices.iter().any(|d| d.enabled);
                        VddStatus {
                            platform: "windows".to_string(),
                            supported: true,
                            installed,
                            enabled,
                            devices,
                            error: None,
                        }
                    }
                    Err(e) => VddStatus {
                        platform: "windows".to_string(),
                        supported: true,
                        installed: false,
                        enabled: false,
                        devices: Vec::new(),
                        error: Some(format!("Failed to parse Get-PnpDevice JSON: {}", e)),
                    },
                }
            }
            Err(e) => VddStatus {
                platform: "windows".to_string(),
                supported: true,
                installed: false,
                enabled: false,
                devices: Vec::new(),
                error: Some(format!("Failed to spawn powershell for PnP probe: {}", e)),
            },
        }
    }

    #[cfg(not(target_os = "windows"))]
    {
        VddStatus {
            platform: std::env::consts::OS.to_string(),
            supported: false,
            installed: false,
            enabled: false,
            devices: Vec::new(),
            error: None,
        }
    }
}

/// Enable or disable a recognized Windows virtual display PnP adapter via built-in `pnputil`.
pub fn toggle_vdd_device(enable: bool, device_id: Option<&str>) -> Result<Value> {
    let action_name = if enable { "vdd_enable" } else { "vdd_disable" };

    #[cfg(not(target_os = "windows"))]
    {
        let _ = device_id;
        bail!(
            "desktop_window action='{}' is only supported on Windows nodes (current OS: {})",
            action_name,
            std::env::consts::OS
        );
    }

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;

        let status = probe_vdd_status();
        if !status.installed {
            return Ok(json!({
                "ok": false,
                "action": action_name,
                "installed": false,
                "enabled": false,
                "message": "No Windows virtual display driver detected.",
                "install_hint": install_hint_json(),
                "vdd_status": status.to_json(),
            }));
        }

        let target = if let Some(req_id) = device_id.map(str::trim).filter(|s| !s.is_empty()) {
            validate_pnp_instance_id(req_id)?;
            status
                .devices
                .iter()
                .find(|d| d.instance_id.eq_ignore_ascii_case(req_id))
                .cloned()
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "device_id '{}' is not a recognized virtual display adapter (refusing to modify non-virtual GPU)",
                        req_id
                    )
                })?
        } else {
            status
                .devices
                .iter()
                .find(|d| d.enabled != enable)
                .or_else(|| status.devices.first())
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("No virtual display adapter found"))?
        };

        validate_pnp_instance_id(&target.instance_id)?;

        if target.enabled == enable {
            return Ok(json!({
                "ok": true,
                "already_in_state": true,
                "action": action_name,
                "device": target.to_json(),
                "vdd_status": status.to_json(),
            }));
        }

        let flag = if enable {
            "/enable-device"
        } else {
            "/disable-device"
        };
        let out = std::process::Command::new("pnputil")
            .args([flag, &target.instance_id])
            .creation_flags(CREATE_NO_WINDOW)
            .output()?;

        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let combined = match (stdout.is_empty(), stderr.is_empty()) {
            (true, true) => String::new(),
            (false, true) => stdout,
            (true, false) => stderr,
            (false, false) => format!("{}\n{}", stdout, stderr),
        };

        if out.status.success() {
            // Allow Windows DWM display topology to settle before re-probing.
            std::thread::sleep(std::time::Duration::from_millis(350));
            let post_status = probe_vdd_status();
            return Ok(json!({
                "ok": true,
                "already_in_state": false,
                "action": action_name,
                "device_id": target.instance_id,
                "friendly_name": target.friendly_name,
                "pnputil_output": combined,
                "vdd_status": post_status.to_json(),
            }));
        }

        let requires_elevation = is_elevation_error(out.status.code(), &combined);
        let elevation_command = format!(
            "Start-Process pnputil -Verb RunAs -ArgumentList '{}', '\"{}\"'",
            flag, target.instance_id
        );
        Ok(json!({
            "ok": false,
            "action": action_name,
            "device_id": target.instance_id,
            "friendly_name": target.friendly_name,
            "exit_code": out.status.code(),
            "requires_elevation": requires_elevation,
            "elevation_command": elevation_command,
            "pnputil_output": combined,
            "vdd_status": status.to_json(),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_vdd_status(supported: bool, installed: bool, enabled: bool) -> VddStatus {
        let devices = if installed {
            vec![VddDevice {
                friendly_name: "Virtual Display Driver by MTT".to_string(),
                instance_id: r"ROOT\MTTVDD\0000".to_string(),
                status: if enabled { "OK" } else { "Error" }.to_string(),
                manufacturer: "MikeTheTech".to_string(),
                enabled,
                problem_code: if enabled { Some(0) } else { Some(22) },
            }]
        } else {
            Vec::new()
        };
        VddStatus {
            platform: "windows".to_string(),
            supported,
            installed,
            enabled,
            devices,
            error: None,
        }
    }

    #[test]
    fn classifies_virtual_vs_physical_display_adapters() {
        assert!(is_virtual_display_adapter(
            "Virtual Display Driver by MTT",
            r"ROOT\DISPLAY\0000",
            "MikeTheTech"
        ));
        assert!(is_virtual_display_adapter(
            "IddSampleDriver Device HDR",
            r"ROOT\IDDSAMPLEDRIVER\0000",
            "Microsoft"
        ));
        assert!(is_virtual_display_adapter(
            "Parsec Virtual Display Adapter",
            r"ROOT\PARSEC\0000",
            "Parsec"
        ));
        assert!(is_virtual_display_adapter(
            "Generic Monitor",
            r"ROOT\MTTVDD\0000",
            "Unknown"
        ));

        assert!(!is_virtual_display_adapter(
            "NVIDIA GeForce RTX 4090",
            r"PCI\VEN_10DE&DEV_2684&SUBSYS_00000000\4&1234",
            "NVIDIA"
        ));
        assert!(!is_virtual_display_adapter(
            "Intel(R) UHD Graphics 770",
            r"PCI\VEN_8086&DEV_4680\3&11583659",
            "Intel Corporation"
        ));
        assert!(!is_virtual_display_adapter(
            "Microsoft Basic Display Adapter",
            r"ROOT\BASICDISPLAY\0000",
            "Microsoft"
        ));
    }

    #[test]
    fn parses_powershell_pnp_json_single_object_and_array_with_problem_variants() {
        let array_json = r#"[
            {"FriendlyName":"NVIDIA GeForce RTX 4060","InstanceId":"PCI\\VEN_10DE&DEV_2882\\4&1","Status":"OK","Manufacturer":"NVIDIA","Problem":0},
            {"FriendlyName":"Virtual Display Driver by MTT","InstanceId":"ROOT\\MTTVDD\\0000","Status":"Error","Manufacturer":"MikeTheTech","Problem":22},
            {"FriendlyName":"Parsec Virtual Display Adapter","InstanceId":"ROOT\\PARSECVDA\\0000","Status":"OK","Manufacturer":"Parsec","Problem":"CM_PROB_NONE"}
        ]"#;
        let devs = parse_windows_pnp_devices_json(array_json).unwrap();
        assert_eq!(devs.len(), 2);
        assert_eq!(devs[0].instance_id, r"ROOT\MTTVDD\0000");
        assert!(!devs[0].enabled);
        assert_eq!(devs[0].problem_code, Some(22));
        assert_eq!(devs[1].instance_id, r"ROOT\PARSECVDA\0000");
        assert!(devs[1].enabled);
        assert_eq!(devs[1].problem_code, Some(0));

        // Single JSON object (PowerShell ConvertTo-Json behavior for 1 item) + string CM_PROB_DISABLED + BOM
        let single_json = "\u{feff}{\"FriendlyName\":\"IddSampleDriver\",\"InstanceId\":\"ROOT\\\\IDDSAMPLEDRIVER\\\\0000\",\"Status\":\"Error\",\"Manufacturer\":\"IddCx\",\"Problem\":\"CM_PROB_DISABLED\"}";
        let single = parse_windows_pnp_devices_json(single_json).unwrap();
        assert_eq!(single.len(), 1);
        assert!(!single[0].enabled);
        assert_eq!(single[0].problem_code, Some(22));

        assert!(parse_windows_pnp_devices_json("   ").unwrap().is_empty());
    }

    #[test]
    fn validates_pnp_instance_id_strictly() {
        assert!(validate_pnp_instance_id(r"ROOT\MTTVDD\0000").is_ok());
        assert!(validate_pnp_instance_id(r"SWD\DRIVERENUM\{1234-5678}&0001").is_ok());
        assert!(validate_pnp_instance_id("").is_err());
        assert!(validate_pnp_instance_id("-enable").is_err());
        assert!(validate_pnp_instance_id("/disable-device").is_err());
        assert!(validate_pnp_instance_id(r"ROOT\MTTVDD\0000; calc.exe").is_err());
        assert!(validate_pnp_instance_id("ROOT\\MTTVDD\\0000\" & whoami").is_err());
    }

    #[test]
    fn resolves_virtual_display_index_across_four_tiers() {
        let primary = DisplayDescriptor {
            id: "monitor-1".to_string(),
            x: 0.0,
            y: 0.0,
            width: 2560.0,
            height: 1440.0,
            is_primary: true,
            scale: 1.5,
        };
        let secondary_phys = DisplayDescriptor {
            id: "monitor-2".to_string(),
            x: 2560.0,
            y: 0.0,
            width: 1920.0,
            height: 1080.0,
            is_primary: false,
            scale: 1.0,
        };
        let explicit_vdd = DisplayDescriptor {
            id: "Virtual Display 1".to_string(),
            x: -1920.0,
            y: 0.0,
            width: 1920.0,
            height: 1080.0,
            is_primary: false,
            scale: 1.0,
        };

        // Tier 1: explicit virtual display name wins even when another secondary monitor exists.
        let vdd_off = sample_vdd_status(true, false, false);
        assert_eq!(
            resolve_virtual_display_index(
                &[primary.clone(), explicit_vdd.clone(), secondary_phys.clone()],
                &vdd_off
            )
            .unwrap(),
            1
        );

        // Tier 2: Windows VDD enabled -> picks last non-primary monitor.
        let vdd_on = sample_vdd_status(true, true, true);
        let third_vdd = DisplayDescriptor {
            id: "monitor-3".to_string(),
            x: 4480.0,
            y: 0.0,
            width: 1920.0,
            height: 1080.0,
            is_primary: false,
            scale: 1.0,
        };
        assert_eq!(
            resolve_virtual_display_index(
                &[primary.clone(), secondary_phys.clone(), third_vdd],
                &vdd_on
            )
            .unwrap(),
            2
        );

        // Tier 3: non-Windows secondary monitor fallback.
        let mac_status = VddStatus {
            platform: "macos".to_string(),
            supported: false,
            installed: false,
            enabled: false,
            devices: Vec::new(),
            error: None,
        };
        assert_eq!(
            resolve_virtual_display_index(&[primary.clone(), secondary_phys], &mac_status).unwrap(),
            1
        );

        // Tier 4: only 1 primary display with disabled VDD gives vdd_enable hint.
        let vdd_disabled = sample_vdd_status(true, true, false);
        let err = resolve_virtual_display_index(&[primary.clone()], &vdd_disabled)
            .unwrap_err()
            .to_string();
        assert!(err.contains("vdd_enable"), "unexpected err: {}", err);

        // Tier 4: only 1 primary display with no VDD gives install URL hint.
        let err_missing = resolve_virtual_display_index(&[primary], &vdd_off)
            .unwrap_err()
            .to_string();
        assert!(err_missing.contains(MTT_VDD_REPO_URL));
    }

    #[test]
    fn computes_move_to_display_geometry_with_negative_coords_and_oversize_clamp() {
        let left_monitor = DisplayDescriptor {
            id: "monitor-left".to_string(),
            x: -1920.0,
            y: 0.0,
            width: 1920.0,
            height: 1080.0,
            is_primary: false,
            scale: 1.0,
        };

        // Window fits inside monitor -> centered, no resize.
        let plan_fit =
            compute_move_to_display_geometry(&left_monitor, Some((100.0, 100.0, 1000.0, 700.0)), 40.0);
        assert_eq!(plan_fit.target_x, -1460.0);
        assert_eq!(plan_fit.target_y, 190.0);
        assert_eq!(plan_fit.resize_width, None);
        assert_eq!(plan_fit.resize_height, None);

        // Oversized window (2560x1440) -> shrunk inside 40px padding and positioned cleanly inside [-1920, 0).
        let plan_shrink =
            compute_move_to_display_geometry(&left_monitor, Some((0.0, 0.0, 2560.0, 1440.0)), 40.0);
        assert_eq!(plan_shrink.target_x, -1880.0);
        assert_eq!(plan_shrink.target_y, 40.0);
        assert_eq!(plan_shrink.resize_width, Some(1840.0));
        assert_eq!(plan_shrink.resize_height, Some(1000.0));

        // Unknown bounds -> top-left padded placement.
        let plan_none = compute_move_to_display_geometry(&left_monitor, None, 40.0);
        assert_eq!(plan_none.target_x, -1880.0);
        assert_eq!(plan_none.target_y, 40.0);
        assert_eq!(plan_none.resize_width, None);
    }

    #[test]
    fn detects_elevation_errors_and_enriches_display_list() {
        assert!(is_elevation_error(Some(5), ""));
        assert!(is_elevation_error(Some(1), "Failed to enable device: Access is denied."));
        assert!(is_elevation_error(Some(1), "错误: 拒绝访问，请使用管理员权限"));
        assert!(!is_elevation_error(Some(259), "No matching devices found."));

        let displays = vec![
            DisplayDescriptor {
                id: "monitor-0".to_string(),
                x: 0.0,
                y: 0.0,
                width: 1920.0,
                height: 1080.0,
                is_primary: true,
                scale: 1.0,
            },
            DisplayDescriptor {
                id: "monitor-1".to_string(),
                x: 1920.0,
                y: 0.0,
                width: 1920.0,
                height: 1080.0,
                is_primary: false,
                scale: 1.0,
            },
        ];
        let payload = build_enriched_displays_payload(&displays, &sample_vdd_status(true, true, true));
        assert_eq!(payload["display_count"], 2);
        assert_eq!(payload["recommended_virtual_screen"], 1);
        assert_eq!(payload["displays"][0]["is_virtual"], false);
        assert_eq!(payload["displays"][1]["is_virtual"], true);
        assert_eq!(payload["displays"][1]["virtual_candidate"], true);
        assert_eq!(payload["vdd"]["enabled"], true);
    }
}
