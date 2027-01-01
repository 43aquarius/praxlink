use serde_json::{json, Value};

/// Controls which tool schemas are exposed directly by `tools/list`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ToolProfile {
    /// Expose every built-in and aggregated upstream tool schema directly (legacy default).
    #[default]
    Full,
    /// Expose only high-frequency core tools plus `discover_tools` and `invoke_tool`.
    Compact,
}

impl ToolProfile {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "full" | "all" | "default" => Some(Self::Full),
            "compact" | "minimal" => Some(Self::Compact),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Compact => "compact",
        }
    }
}

impl std::fmt::Display for ToolProfile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// High-frequency core tools kept visible in `compact` mode.
pub const COMPACT_CORE_TOOLS: &[&str] = &[
    "cluster_list_nodes",
    "fs_read",
    "fs_patch",
    "fs_write",
    "fs_grep",
    "fs_glob",
    "shell_exec",
    "job_poll",
    "git_status_diff",
    "desktop_snapshot",
    "desktop_click",
    "desktop_batch",
    "browser_navigate_snapshot",
    "browser_snapshot",
    "browser_click",
    "skill_list",
    "skill_load",
];

pub fn is_compact_core_tool(name: &str) -> bool {
    COMPACT_CORE_TOOLS.contains(&name)
}

pub fn classify_tool_category(name: &str) -> &'static str {
    if name.starts_with("mcp__") {
        "upstream"
    } else if name.starts_with("fs_") || name == "artifact_read" {
        "fs"
    } else if name == "shell_exec" || name.starts_with("job_") {
        "shell"
    } else if name.starts_with("git_") {
        "git"
    } else if name.starts_with("desktop_") {
        "desktop"
    } else if name.starts_with("browser_") {
        "browser"
    } else if name.starts_with("skill_") {
        "skills"
    } else {
        "ops"
    }
}

pub fn discover_tools_schema() -> Value {
    json!({
        "name": "discover_tools",
        "description": "Discover folded PraxLink and upstream MCP tools when running in compact tool profile. Filter by keyword `query`, `category`, or pass exact tool `names` to fetch their full inputSchema before calling `invoke_tool`.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "query": {
                    "type": "string",
                    "description": "Optional case-insensitive keyword filter matching tool name, description, or category"
                },
                "category": {
                    "type": "string",
                    "enum": ["fs", "shell", "git", "desktop", "browser", "ops", "skills", "upstream"],
                    "description": "Optional tool category filter"
                },
                "names": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Exact tool names to inspect; returns full inputSchema for each matched tool (searches both folded and core tools)"
                },
                "include_schema": {
                    "type": "boolean",
                    "default": false,
                    "description": "Include full inputSchema in results even when `names` is not provided"
                },
                "include_core": {
                    "type": "boolean",
                    "default": false,
                    "description": "Also include already-exposed compact core tools in search results"
                },
                "limit": {
                    "type": "integer",
                    "default": 20,
                    "minimum": 1,
                    "maximum": 100,
                    "description": "Maximum number of tool entries to return"
                }
            }
        }
    })
}

pub fn invoke_tool_schema() -> Value {
    json!({
        "name": "invoke_tool",
        "description": "Invoke any folded or available PraxLink / upstream MCP tool by exact `name` and JSON `arguments`. Enforces the full security pipeline (token auth, L0/L1/L2 policy, HITL approval, KillSwitch, audit logging, and remote node routing). Recursive `invoke_tool` calls are rejected.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "name": {
                    "type": "string",
                    "description": "Exact target tool name (discover via `discover_tools`)"
                },
                "arguments": {
                    "type": "object",
                    "default": {},
                    "description": "JSON arguments object forwarded to the target tool"
                }
            },
            "required": ["name"]
        }
    })
}

/// Filter `all_tools` according to the active `ToolProfile`.
pub fn build_tools_list(all_tools: Vec<Value>, profile: ToolProfile) -> Vec<Value> {
    match profile {
        ToolProfile::Full => all_tools,
        ToolProfile::Compact => {
            let mut out: Vec<Value> = all_tools
                .into_iter()
                .filter(|tool| {
                    tool.get("name")
                        .and_then(|v| v.as_str())
                        .map(is_compact_core_tool)
                        .unwrap_or(false)
                })
                .collect();
            out.push(discover_tools_schema());
            out.push(invoke_tool_schema());
            out
        }
    }
}

/// Execute the `discover_tools` meta-tool against the full tool registry.
pub fn exec_discover_tools(all_tools: &[Value], args: &Value) -> Value {
    let query_raw = args
        .get("query")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let query_tokens: Vec<String> = query_raw
        .map(|q| {
            q.to_ascii_lowercase()
                .split_whitespace()
                .map(|s| s.to_string())
                .collect()
        })
        .unwrap_or_default();

    let category_filter = args
        .get("category")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());

    let requested_names: Vec<String> = args
        .get("names")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(|s| s.trim().to_string()))
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();

    let exact_mode = !requested_names.is_empty();
    let include_schema = args
        .get("include_schema")
        .and_then(|v| v.as_bool())
        .unwrap_or(exact_mode);
    let include_core = args
        .get("include_core")
        .and_then(|v| v.as_bool())
        .unwrap_or(exact_mode);
    let limit = args
        .get("limit")
        .and_then(|v| v.as_u64())
        .unwrap_or(20)
        .clamp(1, 100) as usize;

    let mut folded_count = 0usize;
    let mut matched = Vec::new();

    for tool in all_tools {
        let Some(name) = tool.get("name").and_then(|v| v.as_str()) else {
            continue;
        };
        let is_core = is_compact_core_tool(name);
        if !is_core {
            folded_count += 1;
        }
        if !include_core && is_core {
            continue;
        }

        let category = classify_tool_category(name);
        if let Some(ref cat) = category_filter {
            if category != cat.as_str() {
                continue;
            }
        }

        if exact_mode && !requested_names.iter().any(|n| n == name) {
            continue;
        }

        let description = tool
            .get("description")
            .and_then(|v| v.as_str())
            .unwrap_or("");

        if !query_tokens.is_empty() {
            let haystack = format!("{} {} {}", name, category, description).to_ascii_lowercase();
            if !query_tokens.iter().all(|tok| haystack.contains(tok)) {
                continue;
            }
        }

        let required_params: Vec<String> = tool
            .pointer("/inputSchema/required")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default();

        let mut entry = json!({
            "name": name,
            "category": category,
            "core": is_core,
            "description": description,
            "required": required_params,
        });

        if include_schema {
            if let Some(schema) = tool.get("inputSchema") {
                entry["inputSchema"] = schema.clone();
            }
        }

        matched.push(entry);
        if matched.len() >= limit {
            break;
        }
    }

    let missing_names: Vec<String> = if exact_mode {
        requested_names
            .iter()
            .filter(|req| {
                !all_tools
                    .iter()
                    .any(|t| t.get("name").and_then(|v| v.as_str()) == Some(req.as_str()))
            })
            .cloned()
            .collect()
    } else {
        Vec::new()
    };

    let mut out = json!({
        "total_available": all_tools.len(),
        "folded_count": folded_count,
        "matched_count": matched.len(),
        "tools": matched,
    });
    if !missing_names.is_empty() {
        out["unknown_names"] = json!(missing_names);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use fd_protocol::core_tool_schemas;

    fn sample_registry() -> Vec<Value> {
        let mut all = core_tool_schemas();
        all.extend(fd_tools_browser::browser_tool_schemas());
        all.extend(fd_tools_desktop::desktop_tool_schemas());
        all.push(json!({
            "name": "mcp__demo__ping",
            "description": "Ping upstream demo server",
            "inputSchema": { "type": "object", "properties": {} }
        }));
        all
    }

    #[test]
    fn compact_profile_reduces_tools_and_schema_bytes() {
        let all = sample_registry();
        let full_bytes = serde_json::to_vec(&all).unwrap().len();
        let compact = build_tools_list(all.clone(), ToolProfile::Compact);
        let compact_bytes = serde_json::to_vec(&compact).unwrap().len();

        assert!(compact.len() < all.len());
        assert!(compact_bytes < full_bytes);

        let names: Vec<&str> = compact
            .iter()
            .filter_map(|t| t.get("name").and_then(|v| v.as_str()))
            .collect();
        assert!(names.contains(&"discover_tools"));
        assert!(names.contains(&"invoke_tool"));
        assert!(names.contains(&"fs_read"));
        assert!(names.contains(&"browser_navigate_snapshot"));
        assert!(!names.contains(&"ops_docker_action"));
        assert!(!names.contains(&"browser_eval"));
        assert!(!names.contains(&"mcp__demo__ping"));
    }

    #[test]
    fn discover_tools_supports_query_category_and_exact_schema() {
        let all = sample_registry();

        let by_cat = exec_discover_tools(&all, &json!({ "category": "browser" }));
        let browser_names: Vec<&str> = by_cat["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();
        assert!(browser_names.contains(&"browser_eval"));
        assert!(browser_names.contains(&"browser_profiles"));
        assert!(!browser_names.contains(&"browser_click"));
        assert!(by_cat["tools"][0].get("inputSchema").is_none());

        let by_query = exec_discover_tools(&all, &json!({ "query": "docker" }));
        assert!(by_query["matched_count"].as_u64().unwrap() >= 3);

        let by_upstream = exec_discover_tools(&all, &json!({ "category": "upstream" }));
        assert_eq!(by_upstream["matched_count"].as_u64(), Some(1));
        assert_eq!(by_upstream["tools"][0]["name"], "mcp__demo__ping");

        let exact = exec_discover_tools(
            &all,
            &json!({ "names": ["browser_eval", "fs_read", "no_such_tool"] }),
        );
        assert_eq!(exact["matched_count"].as_u64(), Some(2));
        assert!(exact["tools"][0].get("inputSchema").is_some());
        assert_eq!(exact["unknown_names"], json!(["no_such_tool"]));
    }
}
