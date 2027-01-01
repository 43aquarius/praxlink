use anyhow::{anyhow, bail, Context, Result};
use fd_core::resolve_safe_path;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Component, Path, PathBuf};

pub const DEFAULT_DEBUG_PORT: u16 = 9222;
pub const DEFAULT_ISOLATED_PROFILE_DIR: &str = ".praxlink-browser-profile";
pub const NAMED_PROFILES_ROOT_DIR: &str = ".praxlink-browser-profiles";
pub const DISK_CACHE_SIZE_BYTES: &str = "33554432"; // 32 MiB cap to avoid 500MB+ bloat
pub const MEDIA_CACHE_SIZE_BYTES: &str = "8388608"; // 8 MiB cap

/// Root-level directories inside a Chromium/Edge profile that are purely regenerable caches/models.
/// Never includes cookies, Local Storage, IndexedDB, Login Data, or Extensions.
const ROOT_CACHE_DIRS: &[&str] = &[
    "optimization_guide_model_store",
    "WasmTtsEngine",
    "Safe Browsing",
    "Crashpad",
    "BrowserMetrics",
    "GrShaderCache",
    "GraphiteDawnCache",
    "ShaderCache",
    "Edge Entity Extraction",
    "EdgeLanguageDetectionModel",
    "CertificateRevocation",
    "hyphen-data",
    "segmentation_platform",
];

/// Subdirectories inside `Default/` or `Profile N/` that are purely regenerable caches.
/// Preserves `Network` (Cookies), `Local Storage`, `Session Storage`, `IndexedDB`, `WebStorage`,
/// `Login Data`, `Preferences`, `Extensions`, and `Local Extension Settings`.
const PROFILE_SUBDIR_CACHE_PATHS: &[&[&str]] = &[
    &["Cache"],
    &["Code Cache"],
    &["GPUCache"],
    &["DawnCache"],
    &["DawnGraphiteCache"],
    &["DawnWebGPUCache"],
    &["Service Worker", "CacheStorage"],
    &["Service Worker", "ScriptCache"],
    &["blob_storage"],
    &["BudgetDatabase"],
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BrowserKind {
    Auto,
    Edge,
    Chrome,
}

impl BrowserKind {
    pub fn parse(raw: Option<&str>) -> Result<Self> {
        match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
            None | Some("") | Some("auto") => Ok(Self::Auto),
            Some("edge") | Some("msedge") => Ok(Self::Edge),
            Some("chrome") | Some("chromium") => Ok(Self::Chrome),
            Some(other) => bail!(
                "Invalid browser '{}': expected one of 'auto', 'edge', 'chrome'",
                other
            ),
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Edge => "edge",
            Self::Chrome => "chrome",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProfileMode {
    /// Dedicated workspace profile (`.praxlink-browser-profile` or `.praxlink-browser-profiles/<name>`).
    Isolated,
    /// Attach directly to the user's default Edge/Chrome profile (zero extra disk space; reuses logins).
    Default,
    /// Throwaway temporary profile under OS temp dir.
    Ephemeral,
    /// Caller-specified profile directory.
    Custom,
}

impl ProfileMode {
    pub fn parse(raw: Option<&str>, has_explicit_profile_dir: bool) -> Result<Self> {
        match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
            None | Some("") => {
                if has_explicit_profile_dir {
                    Ok(Self::Custom)
                } else {
                    Ok(Self::Isolated)
                }
            }
            Some("isolated") => Ok(Self::Isolated),
            Some("default") => Ok(Self::Default),
            Some("ephemeral") => Ok(Self::Ephemeral),
            Some("custom") => Ok(Self::Custom),
            Some(other) => bail!(
                "Invalid profile_mode '{}': expected one of 'isolated', 'default', 'ephemeral', 'custom'",
                other
            ),
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Isolated => "isolated",
            Self::Default => "default",
            Self::Ephemeral => "ephemeral",
            Self::Custom => "custom",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DevToolsActivePort {
    pub port: u16,
    pub ws_path: String,
}

impl DevToolsActivePort {
    pub fn ws_url(&self) -> String {
        let path = if self.ws_path.starts_with('/') {
            self.ws_path.clone()
        } else {
            format!("/{}", self.ws_path)
        };
        format!("ws://127.0.0.1:{}{}", self.port, path)
    }
}

#[derive(Debug, Clone)]
pub struct ResolvedProfile {
    pub mode: ProfileMode,
    pub browser: BrowserKind,
    pub profile_name: Option<String>,
    pub profile_dir: Option<PathBuf>,
    pub debug_port: u16,
    pub explicit_port: bool,
    pub auto_launch: bool,
    pub headless: bool,
}

pub fn validate_profile_name(name: &str) -> Result<String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        bail!("profile_name cannot be empty");
    }
    if trimmed.len() > 64 {
        bail!("profile_name '{}' exceeds 64 characters", trimmed);
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        bail!(
            "Invalid profile_name '{}': only ASCII letters, digits, '_' and '-' are allowed",
            trimmed
        );
    }
    Ok(trimmed.to_string())
}

pub fn isolated_profile_path(workspace_root: &Path, profile_name: Option<&str>) -> Result<PathBuf> {
    match profile_name.map(|s| s.trim()) {
        None | Some("") | Some("default") => Ok(workspace_root.join(DEFAULT_ISOLATED_PROFILE_DIR)),
        Some(name) => {
            let safe = validate_profile_name(name)?;
            Ok(workspace_root.join(NAMED_PROFILES_ROOT_DIR).join(safe))
        }
    }
}

pub fn ephemeral_profile_path(debug_port: u16) -> PathBuf {
    std::env::temp_dir().join(format!("praxlink-browser-ephemeral-{}", debug_port))
}

pub fn resolve_profile(workspace_root: &Path, args: &Value) -> Result<ResolvedProfile> {
    let explicit_port = args.get("debug_port").and_then(|v| v.as_u64()).is_some();
    let debug_port = args
        .get("debug_port")
        .and_then(|v| v.as_u64())
        .map(|p| {
            if p == 0 || p > 65535 {
                Err(anyhow!("Invalid debug_port {}: must be 1..65535", p))
            } else {
                Ok(p as u16)
            }
        })
        .transpose()?
        .unwrap_or(DEFAULT_DEBUG_PORT);

    let raw_profile_dir = args
        .get("profile_dir")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let mode = ProfileMode::parse(
        args.get("profile_mode").and_then(|v| v.as_str()),
        raw_profile_dir.is_some(),
    )?;
    let browser = BrowserKind::parse(args.get("browser").and_then(|v| v.as_str()))?;
    let profile_name = args
        .get("profile_name")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(validate_profile_name)
        .transpose()?;
    let auto_launch = args
        .get("auto_launch")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let headless = args
        .get("headless")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    let profile_dir = match mode {
        ProfileMode::Isolated => Some(isolated_profile_path(
            workspace_root,
            profile_name.as_deref(),
        )?),
        ProfileMode::Default => default_user_data_dirs(browser)
            .into_iter()
            .find(|(_, p)| p.exists())
            .map(|(_, p)| p),
        ProfileMode::Ephemeral => Some(ephemeral_profile_path(debug_port)),
        ProfileMode::Custom => {
            let raw = raw_profile_dir.ok_or_else(|| {
                anyhow!("profile_mode='custom' requires a non-empty `profile_dir` parameter")
            })?;
            let p = Path::new(raw);
            if p.is_absolute() {
                if p.components().any(|c| matches!(c, Component::ParentDir)) {
                    bail!("Custom profile_dir '{}' must not contain '..'", raw);
                }
                Some(p.to_path_buf())
            } else {
                Some(resolve_safe_path(workspace_root, raw)?)
            }
        }
    };

    Ok(ResolvedProfile {
        mode,
        browser,
        profile_name,
        profile_dir,
        debug_port,
        explicit_port,
        auto_launch,
        headless,
    })
}

pub fn default_user_data_dirs(kind: BrowserKind) -> Vec<(BrowserKind, PathBuf)> {
    let mut out = Vec::new();
    #[cfg(target_os = "windows")]
    {
        if let Ok(local) = std::env::var("LOCALAPPDATA") {
            let base = PathBuf::from(local);
            let edge = base.join("Microsoft").join("Edge").join("User Data");
            let chrome = base.join("Google").join("Chrome").join("User Data");
            match kind {
                BrowserKind::Edge => out.push((BrowserKind::Edge, edge)),
                BrowserKind::Chrome => out.push((BrowserKind::Chrome, chrome)),
                BrowserKind::Auto => {
                    out.push((BrowserKind::Edge, edge));
                    out.push((BrowserKind::Chrome, chrome));
                }
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Ok(home) = std::env::var("HOME") {
            let base = PathBuf::from(home).join("Library").join("Application Support");
            let chrome = base.join("Google").join("Chrome");
            let edge = base.join("Microsoft Edge");
            match kind {
                BrowserKind::Edge => out.push((BrowserKind::Edge, edge)),
                BrowserKind::Chrome => out.push((BrowserKind::Chrome, chrome)),
                BrowserKind::Auto => {
                    out.push((BrowserKind::Chrome, chrome));
                    out.push((BrowserKind::Edge, edge));
                }
            }
        }
    }
    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    {
        if let Ok(home) = std::env::var("HOME") {
            let base = PathBuf::from(home).join(".config");
            let chrome = base.join("google-chrome");
            let chromium = base.join("chromium");
            let edge = base.join("microsoft-edge");
            match kind {
                BrowserKind::Edge => out.push((BrowserKind::Edge, edge)),
                BrowserKind::Chrome => {
                    out.push((BrowserKind::Chrome, chrome));
                    out.push((BrowserKind::Chrome, chromium));
                }
                BrowserKind::Auto => {
                    out.push((BrowserKind::Chrome, chrome));
                    out.push((BrowserKind::Chrome, chromium));
                    out.push((BrowserKind::Edge, edge));
                }
            }
        }
    }
    out
}

pub fn parse_devtools_active_port(raw: &str) -> Option<DevToolsActivePort> {
    let mut lines = raw.lines().map(str::trim).filter(|l| !l.is_empty());
    let port: u16 = lines.next()?.parse().ok()?;
    if port == 0 {
        return None;
    }
    let ws_path = lines.next()?.to_string();
    if !ws_path.starts_with('/') {
        return None;
    }
    Some(DevToolsActivePort { port, ws_path })
}

pub fn read_devtools_active_port(user_data_dir: &Path) -> Option<DevToolsActivePort> {
    let file = user_data_dir.join("DevToolsActivePort");
    let content = std::fs::read_to_string(file).ok()?;
    parse_devtools_active_port(&content)
}

pub fn discover_default_browser_cdp(
    kind: BrowserKind,
) -> Option<(BrowserKind, PathBuf, DevToolsActivePort)> {
    for (bkind, dir) in default_user_data_dirs(kind) {
        if let Some(active) = read_devtools_active_port(&dir) {
            return Some((bkind, dir, active));
        }
    }
    None
}

pub fn find_browser_binary(kind: BrowserKind) -> Option<(BrowserKind, PathBuf)> {
    let mut candidates: Vec<(BrowserKind, PathBuf)> = Vec::new();

    #[cfg(target_os = "windows")]
    {
        let mut edge = vec![
            PathBuf::from(r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe"),
            PathBuf::from(r"C:\Program Files\Microsoft\Edge\Application\msedge.exe"),
        ];
        let mut chrome = vec![
            PathBuf::from(r"C:\Program Files\Google\Chrome\Application\chrome.exe"),
            PathBuf::from(r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe"),
        ];
        if let Ok(local) = std::env::var("LOCALAPPDATA") {
            let base = PathBuf::from(local);
            edge.push(base.join(r"Microsoft\Edge\Application\msedge.exe"));
            chrome.push(base.join(r"Google\Chrome\Application\chrome.exe"));
        }
        match kind {
            BrowserKind::Edge => candidates.extend(edge.into_iter().map(|p| (BrowserKind::Edge, p))),
            BrowserKind::Chrome => {
                candidates.extend(chrome.into_iter().map(|p| (BrowserKind::Chrome, p)))
            }
            BrowserKind::Auto => {
                candidates.extend(edge.into_iter().map(|p| (BrowserKind::Edge, p)));
                candidates.extend(chrome.into_iter().map(|p| (BrowserKind::Chrome, p)));
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        let edge = vec![PathBuf::from(
            "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
        )];
        let chrome = vec![
            PathBuf::from("/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"),
            PathBuf::from("/Applications/Chromium.app/Contents/MacOS/Chromium"),
        ];
        match kind {
            BrowserKind::Edge => candidates.extend(edge.into_iter().map(|p| (BrowserKind::Edge, p))),
            BrowserKind::Chrome => {
                candidates.extend(chrome.into_iter().map(|p| (BrowserKind::Chrome, p)))
            }
            BrowserKind::Auto => {
                candidates.extend(chrome.into_iter().map(|p| (BrowserKind::Chrome, p)));
                candidates.extend(edge.into_iter().map(|p| (BrowserKind::Edge, p)));
            }
        }
    }
    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    {
        let edge = vec![
            PathBuf::from("/usr/bin/microsoft-edge"),
            PathBuf::from("/usr/bin/microsoft-edge-stable"),
        ];
        let chrome = vec![
            PathBuf::from("/usr/bin/google-chrome"),
            PathBuf::from("/usr/bin/google-chrome-stable"),
            PathBuf::from("/usr/bin/chromium"),
            PathBuf::from("/usr/bin/chromium-browser"),
        ];
        match kind {
            BrowserKind::Edge => candidates.extend(edge.into_iter().map(|p| (BrowserKind::Edge, p))),
            BrowserKind::Chrome => {
                candidates.extend(chrome.into_iter().map(|p| (BrowserKind::Chrome, p)))
            }
            BrowserKind::Auto => {
                candidates.extend(chrome.into_iter().map(|p| (BrowserKind::Chrome, p)));
                candidates.extend(edge.into_iter().map(|p| (BrowserKind::Edge, p)));
            }
        }
    }

    candidates.into_iter().find(|(_, p)| p.exists())
}

pub fn cdp_launch_hint(debug_port: u16, profile_dir: &Path) -> String {
    #[cfg(target_os = "windows")]
    {
        format!(
            "No browser is listening on CDP port {port}. Either pass `auto_launch: true` (or call `browser_launch`), or start an isolated Edge/Chrome debug instance:\n\
             - Edge:   & \"C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe\" --remote-debugging-port={port} --remote-allow-origins=* --user-data-dir=\"{prof}\"\n\
             - Chrome: & \"C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe\" --remote-debugging-port={port} --remote-allow-origins=* --user-data-dir=\"{prof}\"",
            port = debug_port,
            prof = profile_dir.display()
        )
    }
    #[cfg(target_os = "macos")]
    {
        format!(
            "No browser is listening on CDP port {port}. Either pass `auto_launch: true` (or call `browser_launch`), or start an isolated Chrome/Edge debug instance:\n\
             - Chrome: \"/Applications/Google Chrome.app/Contents/MacOS/Google Chrome\" --remote-debugging-port={port} --remote-allow-origins=* --user-data-dir=\"{prof}\"",
            port = debug_port,
            prof = profile_dir.display()
        )
    }
    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    {
        format!(
            "No browser is listening on CDP port {port}. Either pass `auto_launch: true` (or call `browser_launch`), or start an isolated Chromium/Chrome debug instance:\n\
             - google-chrome --remote-debugging-port={port} --remote-allow-origins=* --user-data-dir=\"{prof}\"",
            port = debug_port,
            prof = profile_dir.display()
        )
    }
}

pub fn default_attach_hint(kind: BrowserKind) -> String {
    let page = match kind {
        BrowserKind::Chrome => "chrome://inspect/#remote-debugging",
        BrowserKind::Edge => "edge://inspect/#remote-debugging",
        BrowserKind::Auto => "edge://inspect/#remote-debugging (or chrome://inspect/#remote-debugging)",
    };
    format!(
        "DEFAULT_BROWSER_CDP_UNAVAILABLE: Could not attach to the default browser profile. \
         Modern Chromium (136+) blocks `--remote-debugging-port` on the default User Data directory for security. \
         To reuse your default browser logins with 0 MB extra disk space, open `{}` in your browser and enable Remote Debugging (this creates `DevToolsActivePort` automatically). \
         Alternatively, use `profile_mode: \"isolated\"` with `auto_launch: true` for PraxLink's dedicated profile.",
        page
    )
}

pub fn dir_size_bytes(path: &Path) -> u64 {
    if !path.exists() {
        return 0;
    }
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return 0;
    };
    if meta.is_file() {
        return meta.len();
    }
    if !meta.is_dir() {
        return 0;
    }
    let mut total = 0u64;
    let mut stack = vec![path.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in rd.flatten() {
            let p = entry.path();
            let Ok(m) = std::fs::symlink_metadata(&p) else {
                continue;
            };
            if m.is_file() {
                total = total.saturating_add(m.len());
            } else if m.is_dir() {
                stack.push(p);
            }
        }
    }
    total
}

fn collect_cache_targets(profile_root: &Path) -> Vec<PathBuf> {
    let mut targets = Vec::new();
    for rel in ROOT_CACHE_DIRS {
        let p = profile_root.join(rel);
        if p.exists() {
            targets.push(p);
        }
    }

    if let Ok(rd) = std::fs::read_dir(profile_root) {
        for entry in rd.flatten() {
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            if name_str == "Default" || name_str.starts_with("Profile ") {
                let sub = entry.path();
                if sub.is_dir() {
                    for segs in PROFILE_SUBDIR_CACHE_PATHS {
                        let mut p = sub.clone();
                        for s in *segs {
                            p.push(s);
                        }
                        if p.exists() {
                            targets.push(p);
                        }
                    }
                }
            }
        }
    }

    targets
}

fn bytes_to_mb(bytes: u64) -> f64 {
    ((bytes as f64) / (1024.0 * 1024.0) * 100.0).round() / 100.0
}

pub fn list_profiles(workspace_root: &Path) -> Result<Value> {
    let mut default_browsers = Vec::new();
    for (kind, dir) in default_user_data_dirs(BrowserKind::Auto) {
        let exists = dir.exists();
        let active = if exists {
            read_devtools_active_port(&dir)
        } else {
            None
        };
        default_browsers.push(json!({
            "browser": kind.as_str(),
            "profile_mode": "default",
            "path": dir.display().to_string(),
            "exists": exists,
            "devtools_active_port_ready": active.is_some(),
            "devtools_port": active.as_ref().map(|a| a.port),
            "ws_path": active.as_ref().map(|a| a.ws_path.clone()),
        }));
    }

    let mut isolated_profiles = Vec::new();
    let default_isolated = workspace_root.join(DEFAULT_ISOLATED_PROFILE_DIR);
    if default_isolated.exists() {
        let total = dir_size_bytes(&default_isolated);
        let reclaimable: u64 = collect_cache_targets(&default_isolated)
            .iter()
            .map(|p| dir_size_bytes(p))
            .sum();
        isolated_profiles.push(json!({
            "name": "default",
            "profile_mode": "isolated",
            "path": default_isolated.display().to_string(),
            "total_bytes": total,
            "total_mb": bytes_to_mb(total),
            "reclaimable_cache_bytes": reclaimable,
            "reclaimable_cache_mb": bytes_to_mb(reclaimable),
        }));
    }

    let named_root = workspace_root.join(NAMED_PROFILES_ROOT_DIR);
    if named_root.is_dir() {
        let mut entries: Vec<PathBuf> = std::fs::read_dir(&named_root)?
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        entries.sort();
        for dir in entries {
            let name = dir
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            let total = dir_size_bytes(&dir);
            let reclaimable: u64 = collect_cache_targets(&dir)
                .iter()
                .map(|p| dir_size_bytes(p))
                .sum();
            isolated_profiles.push(json!({
                "name": name,
                "profile_mode": "isolated",
                "path": dir.display().to_string(),
                "total_bytes": total,
                "total_mb": bytes_to_mb(total),
                "reclaimable_cache_bytes": reclaimable,
                "reclaimable_cache_mb": bytes_to_mb(reclaimable),
            }));
        }
    }

    Ok(json!({
        "ok": true,
        "action": "list",
        "default_browsers": default_browsers,
        "isolated_profiles": isolated_profiles,
        "available_modes": ["isolated", "default", "ephemeral", "custom"],
    }))
}

pub fn prune_profile_cache(
    workspace_root: &Path,
    profile_name: Option<&str>,
    dry_run: bool,
) -> Result<Value> {
    let dir = isolated_profile_path(workspace_root, profile_name)?;
    if !dir.exists() {
        bail!(
            "Isolated profile directory does not exist: {}",
            dir.display()
        );
    }

    let before_bytes = dir_size_bytes(&dir);
    let targets = collect_cache_targets(&dir);
    let mut cleaned = Vec::new();
    let mut skipped_locked = Vec::new();
    let mut planned_bytes = 0u64;
    let mut freed_bytes = 0u64;

    for target in targets {
        let size = dir_size_bytes(&target);
        planned_bytes = planned_bytes.saturating_add(size);
        let rel = target
            .strip_prefix(&dir)
            .unwrap_or(&target)
            .display()
            .to_string();

        if dry_run {
            cleaned.push(json!({ "path": rel, "bytes": size, "mb": bytes_to_mb(size) }));
            continue;
        }

        let res = if target.is_dir() {
            std::fs::remove_dir_all(&target)
        } else {
            std::fs::remove_file(&target)
        };

        match res {
            Ok(()) => {
                freed_bytes = freed_bytes.saturating_add(size);
                cleaned.push(json!({ "path": rel, "bytes": size, "mb": bytes_to_mb(size) }));
            }
            Err(e) => {
                let remaining = dir_size_bytes(&target);
                let partial = size.saturating_sub(remaining);
                freed_bytes = freed_bytes.saturating_add(partial);
                skipped_locked.push(json!({
                    "path": rel,
                    "error": e.to_string(),
                    "partially_freed_mb": bytes_to_mb(partial),
                }));
            }
        }
    }

    let after_bytes = if dry_run {
        before_bytes.saturating_sub(planned_bytes)
    } else {
        dir_size_bytes(&dir)
    };

    Ok(json!({
        "ok": true,
        "action": "prune_cache",
        "dry_run": dry_run,
        "profile_name": profile_name.unwrap_or("default"),
        "profile_dir": dir.display().to_string(),
        "before_mb": bytes_to_mb(before_bytes),
        "after_mb": bytes_to_mb(after_bytes),
        "freed_mb": bytes_to_mb(if dry_run { planned_bytes } else { freed_bytes }),
        "cleaned_entries": cleaned,
        "skipped_locked": skipped_locked,
        "preserved": ["Network (Cookies)", "Local Storage", "Session Storage", "IndexedDB", "Login Data", "Extensions"],
    }))
}

pub fn delete_managed_profile(
    workspace_root: &Path,
    profile_name: Option<&str>,
    ephemeral_port: Option<u16>,
) -> Result<Value> {
    let target = if let Some(port) = ephemeral_port {
        ephemeral_profile_path(port)
    } else {
        isolated_profile_path(workspace_root, profile_name)?
    };

    if !target.exists() {
        return Ok(json!({
            "ok": true,
            "action": "delete",
            "deleted": false,
            "profile_dir": target.display().to_string(),
            "note": "Directory did not exist",
        }));
    }

    let before_bytes = dir_size_bytes(&target);
    std::fs::remove_dir_all(&target).with_context(|| {
        format!(
            "Failed to delete profile directory '{}' (close any browser using this profile first)",
            target.display()
        )
    })?;

    Ok(json!({
        "ok": true,
        "action": "delete",
        "deleted": true,
        "profile_dir": target.display().to_string(),
        "freed_mb": bytes_to_mb(before_bytes),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_ws(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "fd_browser_prof_{}_{}",
            tag,
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn parse_devtools_active_port_handles_valid_and_invalid() {
        let valid = "9222\n/devtools/browser/abc-123\n";
        let parsed = parse_devtools_active_port(valid).unwrap();
        assert_eq!(parsed.port, 9222);
        assert_eq!(parsed.ws_path, "/devtools/browser/abc-123");
        assert_eq!(parsed.ws_url(), "ws://127.0.0.1:9222/devtools/browser/abc-123");

        assert!(parse_devtools_active_port("0\n/devtools/browser/x").is_none());
        assert!(parse_devtools_active_port("notaport\n/devtools/browser/x").is_none());
        assert!(parse_devtools_active_port("9222\nrelative-path").is_none());
    }

    #[test]
    fn resolve_profile_supports_isolated_named_default_ephemeral_custom() {
        let ws = temp_ws("resolve");

        // Default isolated -> .praxlink-browser-profile
        let iso = resolve_profile(&ws, &json!({})).unwrap();
        assert_eq!(iso.mode, ProfileMode::Isolated);
        assert_eq!(iso.profile_dir.unwrap(), ws.join(".praxlink-browser-profile"));

        // Named isolated -> .praxlink-browser-profiles/work
        let named = resolve_profile(&ws, &json!({ "profile_name": "work" })).unwrap();
        assert_eq!(named.mode, ProfileMode::Isolated);
        assert_eq!(
            named.profile_dir.unwrap(),
            ws.join(".praxlink-browser-profiles").join("work")
        );

        // Reject traversal in profile_name
        assert!(resolve_profile(&ws, &json!({ "profile_name": "../escape" })).is_err());

        // Ephemeral
        let eph = resolve_profile(&ws, &json!({ "profile_mode": "ephemeral", "debug_port": 9229 })).unwrap();
        assert_eq!(eph.mode, ProfileMode::Ephemeral);
        assert!(eph.profile_dir.unwrap().to_string_lossy().contains("9229"));

        // Back-compat: profile_dir without profile_mode -> Custom inside workspace
        let cust = resolve_profile(&ws, &json!({ "profile_dir": "my-prof" })).unwrap();
        assert_eq!(cust.mode, ProfileMode::Custom);
        assert!(cust.profile_dir.unwrap().ends_with("my-prof"));

        // Reject escaping relative path
        assert!(resolve_profile(&ws, &json!({ "profile_dir": "../outside" })).is_err());

        // Default mode parses cleanly
        let def = resolve_profile(&ws, &json!({ "profile_mode": "default", "browser": "edge" })).unwrap();
        assert_eq!(def.mode, ProfileMode::Default);
        assert_eq!(def.browser, BrowserKind::Edge);

        let _ = std::fs::remove_dir_all(&ws);
    }

    #[test]
    fn prune_profile_cache_cleans_bloat_and_preserves_cookies() {
        let ws = temp_ws("prune");
        let prof = ws.join(".praxlink-browser-profile");
        let cache = prof.join("Default").join("Cache");
        let code_cache = prof.join("Default").join("Code Cache");
        let opt_model = prof.join("optimization_guide_model_store");
        let cookies = prof.join("Default").join("Network");
        let local_storage = prof.join("Default").join("Local Storage");

        std::fs::create_dir_all(&cache).unwrap();
        std::fs::create_dir_all(&code_cache).unwrap();
        std::fs::create_dir_all(&opt_model).unwrap();
        std::fs::create_dir_all(&cookies).unwrap();
        std::fs::create_dir_all(&local_storage).unwrap();

        std::fs::write(cache.join("blob.bin"), vec![0u8; 4096]).unwrap();
        std::fs::write(code_cache.join("js.bin"), vec![0u8; 4096]).unwrap();
        std::fs::write(opt_model.join("model.tflite"), vec![0u8; 4096]).unwrap();
        std::fs::write(cookies.join("Cookies"), b"session-cookie-data").unwrap();
        std::fs::write(local_storage.join("data.ldb"), b"login-token").unwrap();

        // Dry run keeps everything
        let dry = prune_profile_cache(&ws, None, true).unwrap();
        assert_eq!(dry["dry_run"], json!(true));
        assert!(cache.exists());

        // Real prune removes caches, keeps cookies & local storage
        let res = prune_profile_cache(&ws, None, false).unwrap();
        assert_eq!(res["ok"], json!(true));
        assert!(!cache.exists());
        assert!(!code_cache.exists());
        assert!(!opt_model.exists());
        assert!(cookies.join("Cookies").exists());
        assert!(local_storage.join("data.ldb").exists());

        // Delete managed profile works
        let del = delete_managed_profile(&ws, None, None).unwrap();
        assert_eq!(del["deleted"], json!(true));
        assert!(!prof.exists());

        let _ = std::fs::remove_dir_all(&ws);
    }
}
