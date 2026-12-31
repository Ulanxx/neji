//! MCP Schema 膨胀体检：被动解析 `.mcp.json` Server 名称 + 工具命名空间自动聚类 + 手动归组。
//!
//! 严格遵守 2A 拍板边界：绝不主动拉起任何外部 MCP 子进程或发起远程 `tools/list`。

use crate::protocol::RawToolDef;
use crate::types::ToolSchemaSnapshot;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// 从多个 `.mcp.json`（兼容 Claude Code / Cursor / MCP 标准格式）被动提取声明的 MCP Server 名称集合。
pub fn parse_mcp_server_names_from_paths(paths: &[String]) -> BTreeSet<String> {
    let mut servers = BTreeSet::new();
    for p in paths {
        if let Ok(raw) = std::fs::read_to_string(Path::new(p)) {
            for name in parse_mcp_server_names_from_json(&raw) {
                servers.insert(name);
            }
        }
    }
    servers
}

/// 从 JSON 字符串被动解析 `mcpServers` / `servers` 对象键名。
pub fn parse_mcp_server_names_from_json(raw: &str) -> BTreeSet<String> {
    let mut servers = BTreeSet::new();
    let Ok(val) = serde_json::from_str::<Value>(raw) else {
        return servers;
    };
    for key in ["mcpServers", "servers"] {
        if let Some(obj) = val.get(key).and_then(|v| v.as_object()) {
            for server_name in obj.keys() {
                let trimmed = server_name.trim();
                if !trimmed.is_empty() {
                    servers.insert(trimmed.to_string());
                }
            }
        }
    }
    servers
}

/// 将单轮请求的原始工具定义分类归组为带 `server_group` 的快照。
pub fn classify_tools(
    tools: &[RawToolDef],
    known_mcp_servers: &BTreeSet<String>,
    manual_mappings: &BTreeMap<String, String>,
) -> Vec<ToolSchemaSnapshot> {
    // 统计下划线前缀频次，用于零配置自动聚类（当同一前缀出现 >= 2 个工具时成簇）
    let mut prefix_counts: BTreeMap<String, usize> = BTreeMap::new();
    for t in tools {
        if let Some(prefix) = first_underscore_segment(&t.name) {
            *prefix_counts.entry(prefix).or_default() += 1;
        }
    }

    tools
        .iter()
        .map(|t| {
            let group =
                infer_server_group(&t.name, known_mcp_servers, manual_mappings, &prefix_counts);
            ToolSchemaSnapshot {
                name: t.name.clone(),
                server_group: group,
                byte_len: t.byte_len,
                est_tokens: t.est_tokens,
            }
        })
        .collect()
}

fn infer_server_group(
    tool_name: &str,
    known_servers: &BTreeSet<String>,
    manual_mappings: &BTreeMap<String, String>,
    prefix_counts: &BTreeMap<String, usize>,
) -> String {
    // 1. 用户在 UI/CLI 显式手动归组的映射优先级最高
    if let Some(mapped) = manual_mappings.get(tool_name) {
        return mapped.clone();
    }

    // 2. 主流 Claude Code / MCP 桥接约定：`mcp__<server>__<tool>`
    if let Some(rest) = tool_name.strip_prefix("mcp__") {
        if let Some((server, _)) = rest.split_once("__") {
            if !server.is_empty() {
                return server.to_string();
            }
        }
    }

    // 3. 显式分隔符命名空间：`<server>__<tool>` / `<server>.<tool>` / `<server>/<tool>` / `<server>:<tool>`
    for sep in ["__", ".", "/", ":"] {
        if let Some((server, rest)) = tool_name.split_once(sep) {
            if !server.is_empty() && !rest.is_empty() {
                return server.to_string();
            }
        }
    }

    // 4. 利用 `.mcp.json` 被动解析出的已知 Server 名称匹配 `<server>_<tool>` 或 `<server>-<tool>`
    let lower_tool = tool_name.to_ascii_lowercase();
    let mut best_match: Option<&String> = None;
    for server in known_servers {
        let s_lower = server.to_ascii_lowercase();
        let norm_underscore = s_lower.replace('-', "_");
        if (lower_tool.starts_with(&format!("{s_lower}_"))
            || lower_tool.starts_with(&format!("{s_lower}-"))
            || lower_tool.starts_with(&format!("{norm_underscore}_")))
            && best_match.is_none_or(|b| server.len() > b.len())
        {
            best_match = Some(server);
        }
    }
    if let Some(matched) = best_match {
        return matched.clone();
    }

    // 5. 同请求内共享下划线前缀且工具数 >= 2 的自动聚类（排除常见通用动词前缀）
    if let Some(prefix) = first_underscore_segment(tool_name) {
        if prefix_counts.get(&prefix).copied().unwrap_or(0) >= 2 && !is_generic_verb(&prefix) {
            return prefix;
        }
    }

    "(unscoped)".to_string()
}

fn first_underscore_segment(name: &str) -> Option<String> {
    let (head, tail) = name.split_once('_')?;
    if head.len() >= 2 && !tail.is_empty() {
        Some(head.to_string())
    } else {
        None
    }
}

fn is_generic_verb(prefix: &str) -> bool {
    matches!(
        prefix.to_ascii_lowercase().as_str(),
        "get"
            | "set"
            | "list"
            | "read"
            | "write"
            | "create"
            | "update"
            | "delete"
            | "run"
            | "find"
            | "search"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_mcp_tools_with_passive_config_and_manual_override() {
        let mcp_json = r#"{
            "mcpServers": {
                "linear-ops": { "command": "npx", "args": ["-y", "linear-mcp"] },
                "postgres": { "url": "http://localhost:8080/sse" }
            }
        }"#;
        let known = parse_mcp_server_names_from_json(mcp_json);
        assert!(known.contains("linear-ops"));
        assert!(known.contains("postgres"));

        let mut manual = BTreeMap::new();
        manual.insert("bare_custom_tool".to_string(), "internal-crm".to_string());

        let defs = vec![
            RawToolDef {
                name: "mcp__github__list_issues".into(),
                byte_len: 400,
                est_tokens: 105,
            },
            RawToolDef {
                name: "linear_ops_create_ticket".into(),
                byte_len: 300,
                est_tokens: 80,
            },
            RawToolDef {
                name: "postgres_query".into(),
                byte_len: 200,
                est_tokens: 55,
            },
            RawToolDef {
                name: "bare_custom_tool".into(),
                byte_len: 100,
                est_tokens: 28,
            },
            RawToolDef {
                name: "read_file".into(),
                byte_len: 120,
                est_tokens: 32,
            },
        ];
        let classified = classify_tools(&defs, &known, &manual);
        assert_eq!(classified[0].server_group, "github");
        assert_eq!(classified[1].server_group, "linear-ops");
        assert_eq!(classified[2].server_group, "postgres");
        assert_eq!(classified[3].server_group, "internal-crm");
        assert_eq!(classified[4].server_group, "(unscoped)");
    }
}
