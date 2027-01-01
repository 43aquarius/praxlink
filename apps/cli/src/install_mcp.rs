use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClientKind {
    ClaudeDesktop,
    ClaudeCode,
    Cursor,
    Windsurf,
    Vscode,
    Cline,
    Custom,
}

impl ClientKind {
    fn id(self) -> &'static str {
        match self {
            Self::ClaudeDesktop => "claude-desktop",
            Self::ClaudeCode => "claude-code",
            Self::Cursor => "cursor",
            Self::Windsurf => "windsurf",
            Self::Vscode => "vscode",
            Self::Cline => "cline",
            Self::Custom => "custom",
        }
    }

    fn root_key(self) -> &'static str {
        match self {
            Self::Vscode => "servers",
            _ => "mcpServers",
        }
    }

    fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "claude-desktop" | "claude_desktop" | "claude" => Ok(Self::ClaudeDesktop),
            "claude-code" | "claude_code" => Ok(Self::ClaudeCode),
            "cursor" => Ok(Self::Cursor),
            "windsurf" => Ok(Self::Windsurf),
            "vscode" | "vs-code" | "code" => Ok(Self::Vscode),
            "cline" => Ok(Self::Cline),
            other => Err(anyhow!(
                "Unknown MCP client target '{}'. Supported: claude-desktop, claude-code, cursor, windsurf, vscode, cline, all",
                other
            )),
        }
    }

    const ALL: [ClientKind; 6] = [
        Self::ClaudeDesktop,
        Self::ClaudeCode,
        Self::Cursor,
        Self::Windsurf,
        Self::Vscode,
        Self::Cline,
    ];
}

pub struct InstallMcpOptions {
    pub target: Option<String>,
    pub path: Option<PathBuf>,
    pub name: String,
    pub url: String,
    pub token: Option<String>,
    pub path_auth: bool,
    pub tool_profile: Option<String>,
    pub dry_run: bool,
    pub no_backup: bool,
    pub keep_existing: bool,
    pub json: bool,
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
}

fn resolve_default_config_path(kind: ClientKind) -> Result<PathBuf> {
    match kind {
        ClientKind::Vscode => Ok(PathBuf::from(".vscode").join("mcp.json")),
        ClientKind::ClaudeCode => {
            let h = home_dir().ok_or_else(|| anyhow!("Could not determine home directory"))?;
            Ok(h.join(".claude.json"))
        }
        ClientKind::Cursor => {
            let h = home_dir().ok_or_else(|| anyhow!("Could not determine home directory"))?;
            Ok(h.join(".cursor").join("mcp.json"))
        }
        ClientKind::Windsurf => {
            let h = home_dir().ok_or_else(|| anyhow!("Could not determine home directory"))?;
            Ok(h.join(".codeium").join("windsurf").join("mcp_config.json"))
        }
        ClientKind::ClaudeDesktop => {
            #[cfg(target_os = "windows")]
            {
                let base = std::env::var_os("APPDATA")
                    .map(PathBuf::from)
                    .or_else(|| home_dir().map(|h| h.join("AppData").join("Roaming")))
                    .ok_or_else(|| anyhow!("Could not determine APPDATA directory"))?;
                return Ok(base.join("Claude").join("claude_desktop_config.json"));
            }
            #[cfg(target_os = "macos")]
            {
                let h = home_dir().ok_or_else(|| anyhow!("Could not determine home directory"))?;
                return Ok(h
                    .join("Library")
                    .join("Application Support")
                    .join("Claude")
                    .join("claude_desktop_config.json"));
            }
            #[cfg(not(any(target_os = "windows", target_os = "macos")))]
            {
                let base = std::env::var_os("XDG_CONFIG_HOME")
                    .map(PathBuf::from)
                    .or_else(|| home_dir().map(|h| h.join(".config")))
                    .ok_or_else(|| anyhow!("Could not determine XDG_CONFIG_HOME directory"))?;
                return Ok(base.join("Claude").join("claude_desktop_config.json"));
            }
        }
        ClientKind::Cline => {
            #[cfg(target_os = "windows")]
            {
                let base = std::env::var_os("APPDATA")
                    .map(PathBuf::from)
                    .or_else(|| home_dir().map(|h| h.join("AppData").join("Roaming")))
                    .ok_or_else(|| anyhow!("Could not determine APPDATA directory"))?;
                return Ok(base
                    .join("Code")
                    .join("User")
                    .join("globalStorage")
                    .join("saoudrizwan.claude-dev")
                    .join("settings")
                    .join("cline_mcp_settings.json"));
            }
            #[cfg(target_os = "macos")]
            {
                let h = home_dir().ok_or_else(|| anyhow!("Could not determine home directory"))?;
                return Ok(h
                    .join("Library")
                    .join("Application Support")
                    .join("Code")
                    .join("User")
                    .join("globalStorage")
                    .join("saoudrizwan.claude-dev")
                    .join("settings")
                    .join("cline_mcp_settings.json"));
            }
            #[cfg(not(any(target_os = "windows", target_os = "macos")))]
            {
                let base = std::env::var_os("XDG_CONFIG_HOME")
                    .map(PathBuf::from)
                    .or_else(|| home_dir().map(|h| h.join(".config")))
                    .ok_or_else(|| anyhow!("Could not determine XDG_CONFIG_HOME directory"))?;
                return Ok(base
                    .join("Code")
                    .join("User")
                    .join("globalStorage")
                    .join("saoudrizwan.claude-dev")
                    .join("settings")
                    .join("cline_mcp_settings.json"));
            }
        }
        ClientKind::Custom => bail!("Custom target requires --path <FILE>"),
    }
}

fn append_tool_profile_query(url: &str, tool_profile: Option<&str>) -> String {
    let Some(raw) = tool_profile.map(str::trim).filter(|s| !s.is_empty()) else {
        return url.to_string();
    };
    let lower = raw.to_ascii_lowercase();
    if lower != "compact" {
        return url.to_string();
    }
    if url.contains("tool_profile=") {
        return url.to_string();
    }
    if url.contains('?') {
        format!("{}&tool_profile=compact", url)
    } else {
        format!("{}?tool_profile=compact", url)
    }
}

fn build_server_entry(
    kind: ClientKind,
    raw_url: &str,
    token: Option<&str>,
    path_auth: bool,
    tool_profile: Option<&str>,
) -> Value {
    let trimmed = raw_url.trim();
    let (base_part, existing_query) = match trimmed.split_once('?') {
        Some((b, q)) => (b.trim_end_matches('/'), Some(q)),
        None => (trimmed.trim_end_matches('/'), None),
    };
    let clean_token = token.map(str::trim).filter(|s| !s.is_empty());

    let mut effective_url = if path_auth {
        if let Some(tok) = clean_token {
            format!("{}/{}", base_part, tok)
        } else {
            base_part.to_string()
        }
    } else {
        base_part.to_string()
    };
    if let Some(q) = existing_query {
        effective_url.push('?');
        effective_url.push_str(q);
    }
    effective_url = append_tool_profile_query(&effective_url, tool_profile);

    let mut entry = Map::new();
    match kind {
        ClientKind::Vscode => {
            entry.insert("type".to_string(), json!("http"));
            entry.insert("url".to_string(), json!(effective_url));
        }
        ClientKind::Cline | ClientKind::ClaudeCode => {
            entry.insert("type".to_string(), json!("streamableHttp"));
            entry.insert("url".to_string(), json!(effective_url));
        }
        _ => {
            entry.insert("url".to_string(), json!(effective_url));
        }
    }

    if !path_auth {
        if let Some(tok) = clean_token {
            entry.insert(
                "headers".to_string(),
                json!({
                    "Authorization": format!("Bearer {}", tok)
                }),
            );
        }
    }
    Value::Object(entry)
}

fn merge_mcp_json(
    existing_raw: Option<&str>,
    path_label: &Path,
    root_key: &str,
    server_name: &str,
    entry: Value,
    keep_existing: bool,
) -> Result<(&'static str, String)> {
    let mut root_obj: Map<String, Value> = match existing_raw {
        None => Map::new(),
        Some(raw) if raw.trim_start_matches('\u{feff}').trim().is_empty() => Map::new(),
        Some(raw) => {
            let clean = raw.trim_start_matches('\u{feff}');
            let parsed: Value = serde_json::from_str(clean).with_context(|| {
                format!(
                    "Refusing to overwrite invalid JSON config file: {}",
                    path_label.display()
                )
            })?;
            match parsed {
                Value::Object(map) => map,
                _ => {
                    bail!(
                        "Refusing to modify config file whose JSON root is not an object: {}",
                        path_label.display()
                    );
                }
            }
        }
    };

    let servers_val = root_obj
        .entry(root_key.to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    let servers_obj = servers_val.as_object_mut().ok_or_else(|| {
        anyhow!(
            "Refusing to modify '{}': existing '{}' key is not a JSON object",
            path_label.display(),
            root_key
        )
    })?;

    let status = match servers_obj.get(server_name) {
        None => {
            servers_obj.insert(server_name.to_string(), entry);
            "created"
        }
        Some(existing) if existing == &entry => "unchanged",
        Some(_) if keep_existing => "kept_existing",
        Some(_) => {
            servers_obj.insert(server_name.to_string(), entry);
            "updated"
        }
    };

    let mut rendered = serde_json::to_string_pretty(&Value::Object(root_obj))?;
    rendered.push('\n');
    Ok((status, rendered))
}

fn backup_path_for(target: &Path) -> PathBuf {
    let mut s = target.as_os_str().to_os_string();
    s.push(".bak");
    PathBuf::from(s)
}

fn write_atomic(target: &Path, contents: &str, create_backup: bool) -> Result<Option<PathBuf>> {
    if let Some(parent) = target.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).with_context(|| {
                format!("Failed to create parent directory: {}", parent.display())
            })?;
        }
    }

    let backup_written = if create_backup && target.is_file() {
        let bak = backup_path_for(target);
        std::fs::copy(target, &bak).with_context(|| {
            format!(
                "Failed to create backup '{}' before updating '{}'",
                bak.display(),
                target.display()
            )
        })?;
        Some(bak)
    } else {
        None
    };

    let tmp_name = format!(
        ".{}.praxlink.{}.tmp",
        target
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("mcp.json"),
        std::process::id()
    );
    let tmp_path = match target.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(tmp_name),
        _ => PathBuf::from(tmp_name),
    };

    std::fs::write(&tmp_path, contents.as_bytes()).with_context(|| {
        format!("Failed to write temporary file: {}", tmp_path.display())
    })?;
    if let Err(e) = std::fs::rename(&tmp_path, target) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(e).with_context(|| {
            format!(
                "Failed to replace '{}' atomically from '{}'",
                target.display(),
                tmp_path.display()
            )
        });
    }
    Ok(backup_written)
}

fn resolve_targets(opts: &InstallMcpOptions) -> Result<Vec<(ClientKind, PathBuf)>> {
    if let Some(ref custom_path) = opts.path {
        let kind = match opts.target.as_deref() {
            Some(t) if !t.trim().eq_ignore_ascii_case("all") => ClientKind::parse(t)?,
            _ => ClientKind::Custom,
        };
        return Ok(vec![(kind, custom_path.clone())]);
    }

    let Some(ref raw_target) = opts.target else {
        bail!(
            "Specify --target <claude-desktop|claude-code|cursor|windsurf|vscode|cline|all> or --path <FILE>"
        );
    };

    if raw_target.trim().eq_ignore_ascii_case("all") {
        let mut out = Vec::with_capacity(ClientKind::ALL.len());
        for kind in ClientKind::ALL {
            out.push((kind, resolve_default_config_path(kind)?));
        }
        return Ok(out);
    }

    let kind = ClientKind::parse(raw_target)?;
    Ok(vec![(kind, resolve_default_config_path(kind)?)])
}

pub fn run_install_mcp(opts: InstallMcpOptions) -> Result<()> {
    let server_name = opts.name.trim();
    if server_name.is_empty() {
        bail!("--name must not be empty");
    }
    let url = opts.url.trim();
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        bail!(
            "Invalid --url '{}': expected an http:// or https:// MCP endpoint",
            url
        );
    }
    if let Some(ref tp) = opts.tool_profile {
        if fd_hub::ToolProfile::parse(tp).is_none() {
            bail!(
                "Invalid --tool-profile '{}': expected 'full' or 'compact'",
                tp
            );
        }
    }

    let targets = resolve_targets(&opts)?;
    let mut results = Vec::with_capacity(targets.len());

    for (kind, path) in targets {
        let existed = path.is_file();
        let existing_raw = if existed {
            Some(
                std::fs::read_to_string(&path)
                    .with_context(|| format!("Failed to read existing config: {}", path.display()))?,
            )
        } else {
            None
        };

        let entry = build_server_entry(
            kind,
            url,
            opts.token.as_deref(),
            opts.path_auth,
            opts.tool_profile.as_deref(),
        );
        let root_key = kind.root_key();
        let (status, merged_json) = merge_mcp_json(
            existing_raw.as_deref(),
            &path,
            root_key,
            server_name,
            entry,
            opts.keep_existing,
        )?;

        let backup_path = if !opts.dry_run && matches!(status, "created" | "updated") {
            write_atomic(&path, &merged_json, !opts.no_backup)?
        } else {
            None
        };

        results.push(json!({
            "target": kind.id(),
            "path": path.display().to_string(),
            "root_key": root_key,
            "server_name": server_name,
            "existed": existed,
            "status": status,
            "dry_run": opts.dry_run,
            "backup": backup_path.as_ref().map(|p| p.display().to_string()),
            "preview": if opts.dry_run { Some(merged_json) } else { None },
        }));
    }

    if opts.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "dry_run": opts.dry_run,
                "results": results,
            }))?
        );
        return Ok(());
    }

    for r in results {
        let target = r["target"].as_str().unwrap_or("");
        let path = r["path"].as_str().unwrap_or("");
        let status = r["status"].as_str().unwrap_or("");
        let action_label = if opts.dry_run {
            format!("DRY-RUN ({})", status)
        } else {
            status.to_uppercase()
        };
        println!("[{}] {} -> {}", action_label, target, path);
        if let Some(bak) = r["backup"].as_str() {
            println!("  backup : {}", bak);
        }
        if opts.dry_run {
            if let Some(preview) = r["preview"].as_str() {
                println!("--- preview ---");
                print!("{}", preview);
                println!("---------------");
            }
        }
    }
    Ok(())
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_server_entry_appends_compact_tool_profile_query() {
        let base = format!("{}://{}:{}/mcp", "http", "127.0.0.1", 8765);
        let entry = build_server_entry(
            ClientKind::Cursor,
            &base,
            Some("tok123"),
            false,
            Some("compact"),
        );
        assert_eq!(entry["url"], format!("{}?tool_profile=compact", base));
        assert_eq!(entry["headers"]["Authorization"], "Bearer tok123");

        let path_entry = build_server_entry(
            ClientKind::ClaudeCode,
            &base,
            Some("tok123"),
            true,
            Some("compact"),
        );
        assert_eq!(
            path_entry["url"],
            format!("{}/tok123?tool_profile=compact", base)
        );
        assert!(path_entry.get("headers").is_none());

        let full_entry = build_server_entry(
            ClientKind::Vscode,
            &base,
            None,
            false,
            Some("full"),
        );
        assert_eq!(full_entry["url"], base);
    }
}
