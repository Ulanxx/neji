//! 100% 无损主动护栏与三态熔断器（off / warn / block）。
//!
//! 铁律：
//! 1. 绝不黑盒篡改 Prompt 自然语言，绝不偷换模型；
//! 2. `tools[]` 排序严格保护 Anthropic 已有 `cache_control` 断点语义；
//! 3. 自动断点严格守 4 断点上限、仅作用于原生 Anthropic 协议；
//! 4. 首次开箱默认 `Warn`（零误杀），持续失血告警永不发 429 拦截。

use crate::config::GuardrailConfig;
use crate::protocol::{extract_cache_control, extract_tool_name, parse_request, sort_value_keys};
use crate::types::{
    CacheDialect, GuardMode, GuardrailAction, SessionOverride, TurnRecord, WireProtocol,
};
use serde_json::{json, Value};

/// 无损规范化与断点补齐执行结果。
pub struct RewriteOutcome {
    pub body: Value,
    pub modified: bool,
    pub action: GuardrailAction,
    /// Dry-Run 模式下估算被新断点覆盖的可缓存前缀 token 规模。
    pub dry_run_breakpoint_tokens: u64,
}

/// 在发往上游前执行 100% 无损规范化（工具排序 / Schema key 排序 / Anthropic 安全断点 / OpenAI 流式用量）。
pub fn apply_lossless_rewrites(
    raw_body: &Value,
    protocol: WireProtocol,
    cache_dialect: CacheDialect,
    cfg: &GuardrailConfig,
    min_cacheable_tokens: u64,
) -> RewriteOutcome {
    let mut body = raw_body.clone();
    let mut action = GuardrailAction::default();
    let mut modified = false;
    let mut dry_run_breakpoint_tokens = 0u64;

    // 1. 递归规范化 tool schema 的 JSON Object 键名顺序（100% 语义等价）
    if cfg.stabilize_schema_keys && stabilize_tool_schema_keys(&mut body) {
        action.stabilized_schema_keys = true;
        modified = true;
    }

    // 2. 断点安全的 `tools[]` 数组排序（严防打断用户已有 Anthropic cache_control）
    if cfg.stabilize_tools_order && stabilize_tools_array_safely(&mut body) {
        action.stabilized_tools_order = true;
        modified = true;
    }

    // 3. Anthropic `cache_control` 安全自动补齐（限定原生 anthropic 线协议，不向第三方中转注入非标字段）
    let allow_anthropic_bp = protocol == WireProtocol::Anthropic
        && matches!(cache_dialect, CacheDialect::Auto | CacheDialect::Anthropic);
    if allow_anthropic_bp && (cfg.auto_breakpoints || cfg.auto_breakpoints_dry_run) {
        let parsed = parse_request(protocol, &body, None);
        if parsed.total_est_tokens >= min_cacheable_tokens && parsed.total_breakpoints < 4 {
            if cfg.auto_breakpoints && !cfg.auto_breakpoints_dry_run {
                let added = inject_anthropic_breakpoints(&mut body, parsed.total_breakpoints);
                if added > 0 {
                    action.injected_breakpoints = added;
                    modified = true;
                }
            } else if cfg.auto_breakpoints_dry_run {
                let mut sim_body = body.clone();
                let added = inject_anthropic_breakpoints(&mut sim_body, parsed.total_breakpoints);
                if added > 0 {
                    action.dry_run_breakpoints = added;
                    // 估算可缓存前缀为除最后一条新 user 消息外的总 token
                    let last_msg_tokens = parsed
                        .sections
                        .last()
                        .filter(|s| s.section == "messages")
                        .map(|s| s.est_tokens)
                        .unwrap_or(0);
                    dry_run_breakpoint_tokens =
                        parsed.total_est_tokens.saturating_sub(last_msg_tokens);
                }
            }
        }
    }

    // 4. OpenAI Chat 流式用量增强（未显式设 include_usage: false 时无损补充，遇 400 由代理层自动回退）
    if protocol == WireProtocol::OpenaiChat
        && cfg.inject_openai_stream_usage
        && body.get("stream").and_then(|v| v.as_bool()) == Some(true)
    {
        let explicit_false = body
            .get("stream_options")
            .and_then(|o| o.get("include_usage"))
            .and_then(|v| v.as_bool())
            == Some(false);
        let already_true = body
            .get("stream_options")
            .and_then(|o| o.get("include_usage"))
            .and_then(|v| v.as_bool())
            == Some(true);

        if !explicit_false && !already_true {
            if let Some(obj) = body.as_object_mut() {
                let opts = obj
                    .entry("stream_options")
                    .or_insert_with(|| Value::Object(serde_json::Map::new()));
                if let Some(opts_map) = opts.as_object_mut() {
                    opts_map.insert("include_usage".to_string(), Value::Bool(true));
                    action.injected_stream_usage = true;
                    modified = true;
                }
            }
        }
    }

    RewriteOutcome {
        body,
        modified,
        action,
        dry_run_breakpoint_tokens,
    }
}

/// 递归重排每个 tool 定义里的 `input_schema` / `parameters` / tool 对象内键名顺序。
fn stabilize_tool_schema_keys(body: &mut Value) -> bool {
    let Some(tools) = body.get_mut("tools").and_then(|v| v.as_array_mut()) else {
        return false;
    };
    let before = serde_json::to_string(tools).unwrap_or_default();
    for tool in tools.iter_mut() {
        *tool = sort_value_keys(tool);
    }
    let after = serde_json::to_string(tools).unwrap_or_default();
    before != after
}

/// 断点安全的 `tools[]` 字典序稳定排序：
/// - 若无 `cache_control`：整体按名称稳定排序；
/// - 若仅原最后一项带 `cache_control`（标准「缓存整组 tools」写法）：提取断点，整体排序后迁回新末尾；
/// - 若存在中间分段断点：仅在各断点分段区间内部排序，绝不跨断点边界移动工具。
fn stabilize_tools_array_safely(body: &mut Value) -> bool {
    let Some(tools) = body.get_mut("tools").and_then(|v| v.as_array_mut()) else {
        return false;
    };
    if tools.len() <= 1 {
        return false;
    }

    let before = serde_json::to_string(tools).unwrap_or_default();
    let bp_indices: Vec<usize> = tools
        .iter()
        .enumerate()
        .filter_map(|(i, t)| extract_cache_control(t).0.then_some(i))
        .collect();

    if bp_indices.is_empty() {
        tools.sort_by_key(|t| extract_tool_name(t).unwrap_or_default());
    } else if bp_indices.len() == 1 && bp_indices[0] == tools.len() - 1 {
        // 仅最后一项带断点：拔下原断点 -> 整体稳定排序 -> 原封不动挂回新最后一项
        let saved_cc = tools
            .last_mut()
            .and_then(|t| t.as_object_mut())
            .and_then(|m| m.remove("cache_control"));
        tools.sort_by_key(|t| extract_tool_name(t).unwrap_or_default());
        if let (Some(cc), Some(last_obj)) =
            (saved_cc, tools.last_mut().and_then(|t| t.as_object_mut()))
        {
            last_obj.insert("cache_control".to_string(), cc);
        }
    } else {
        // 多段或中间显式断点：仅在每个断点分段内部排序，不跨断点移动工具
        let mut start = 0usize;
        for &bp_idx in &bp_indices {
            // 保留位于 bp_idx 的锚点断点在其分段末尾（先取出断点，对 start..=bp_idx 排序后挂回 bp_idx）
            let saved_cc = tools[bp_idx]
                .as_object_mut()
                .and_then(|m| m.remove("cache_control"));
            tools[start..=bp_idx].sort_by_key(|t| extract_tool_name(t).unwrap_or_default());
            if let (Some(cc), Some(obj)) = (saved_cc, tools[bp_idx].as_object_mut()) {
                obj.insert("cache_control".to_string(), cc);
            }
            start = bp_idx + 1;
        }
        if start < tools.len() {
            tools[start..].sort_by_key(|t| extract_tool_name(t).unwrap_or_default());
        }
    }

    let after = serde_json::to_string(tools).unwrap_or_default();
    before != after
}

/// 在不覆盖用户已有断点与 TTL、严格遵守最多 4 个断点上限的前提下，为 Anthropic 请求补齐断点。
fn inject_anthropic_breakpoints(body: &mut Value, existing_breakpoints: usize) -> usize {
    let mut remaining = 4usize.saturating_sub(existing_breakpoints);
    if remaining == 0 {
        return 0;
    }
    let mut added = 0usize;
    let ephemeral = json!({ "type": "ephemeral" });

    // 1. 末尾 tool
    if remaining > 0 {
        if let Some(tools) = body.get_mut("tools").and_then(|v| v.as_array_mut()) {
            let any_bp = tools.iter().any(|t| extract_cache_control(t).0);
            if !any_bp {
                if let Some(obj) = tools.last_mut().and_then(|t| t.as_object_mut()) {
                    obj.insert("cache_control".to_string(), ephemeral.clone());
                    remaining -= 1;
                    added += 1;
                }
            }
        }
    }

    // 2. 末尾 system block（字符串无损升级为单元素 text block）
    if remaining > 0 {
        if let Some(sys) = body.get_mut("system") {
            match sys {
                Value::String(text) if !text.is_empty() => {
                    let s = text.clone();
                    *sys = json!([{
                        "type": "text",
                        "text": s,
                        "cache_control": ephemeral.clone()
                    }]);
                    remaining -= 1;
                    added += 1;
                }
                Value::Array(blocks) if !blocks.is_empty() => {
                    let any_bp = blocks.iter().any(|b| extract_cache_control(b).0);
                    if !any_bp {
                        if let Some(last_obj) = blocks.last_mut().and_then(|b| b.as_object_mut()) {
                            last_obj.insert("cache_control".to_string(), ephemeral.clone());
                            remaining -= 1;
                            added += 1;
                        }
                    }
                }
                _ => {}
            }
        }
    }

    // 3. 倒数第 2 条历史消息的最后一个块（实现滑动历史缓存）
    if remaining > 0 {
        if let Some(msgs) = body.get_mut("messages").and_then(|v| v.as_array_mut()) {
            if msgs.len() >= 2 {
                let target_idx = msgs.len() - 2;
                let has_recent_bp = msgs[target_idx..].iter().any(message_has_breakpoint);
                if !has_recent_bp && attach_breakpoint_to_message(&mut msgs[target_idx], ephemeral)
                {
                    added += 1;
                }
            }
        }
    }

    added
}

fn message_has_breakpoint(msg: &Value) -> bool {
    if extract_cache_control(msg).0 {
        return true;
    }
    msg.get("content")
        .and_then(|c| c.as_array())
        .is_some_and(|arr| arr.iter().any(|b| extract_cache_control(b).0))
}

fn attach_breakpoint_to_message(msg: &mut Value, cc: Value) -> bool {
    let Some(content) = msg.get_mut("content") else {
        return false;
    };
    match content {
        Value::String(s) if !s.is_empty() => {
            let text = s.clone();
            *content = json!([{
                "type": "text",
                "text": text,
                "cache_control": cc
            }]);
            true
        }
        Value::Array(blocks) if !blocks.is_empty() => {
            if let Some(last_obj) = blocks.last_mut().and_then(|b| b.as_object_mut()) {
                last_obj.insert("cache_control".to_string(), cc);
                return true;
            }
            false
        }
        _ => false,
    }
}

/// 预检熔断判定结果。
#[derive(Debug, Clone)]
pub struct PreFlightVerdict {
    pub blocked: bool,
    pub tripped_rule: Option<String>,
    pub message: Option<String>,
    pub warnings: Vec<String>,
    pub consumed_allow_once: bool,
}

/// 请求发往上游前的预算与重复工具死循环预检。
pub fn evaluate_pre_flight(
    cfg: &GuardrailConfig,
    session_turns: &[TurnRecord],
    session_spent_usd: f64,
    daily_spent_usd: f64,
    is_model_priced: bool,
    session_override: Option<&SessionOverride>,
) -> PreFlightVerdict {
    let mut warnings = Vec::new();
    let mut block_candidate: Option<(String, String)> = None;

    let extra_budget = session_override.map(|o| o.extra_budget_usd).unwrap_or(0.0);
    let ignore_loop_until = session_override
        .map(|o| o.ignore_loop_until_turn)
        .unwrap_or(0);
    let next_turn_idx = session_turns.len() as u32 + 1;

    // 规则 1：单会话消费上限（仅已定价模型触发金额上限）
    if is_model_priced {
        if let Some(base_cap) = cfg.session_cap_usd {
            let effective_cap = base_cap + extra_budget;
            let mode = cfg.effective_session_cap_mode();
            if mode != GuardMode::Off && session_spent_usd >= effective_cap {
                let msg = format!(
                    "Session spend ${:.2} reached cap ${:.2}",
                    session_spent_usd, effective_cap
                );
                match mode {
                    GuardMode::Warn => warnings.push(msg),
                    GuardMode::Block => {
                        block_candidate = Some(("session_budget_cap".to_string(), msg));
                    }
                    GuardMode::Off => {}
                }
            }
        }

        // 规则 2：单日非 CI 累计消费上限
        if let Some(daily_cap) = cfg.daily_cap_usd {
            let mode = cfg.effective_daily_cap_mode();
            if mode != GuardMode::Off && daily_spent_usd >= daily_cap {
                let msg = format!(
                    "Daily spend ${:.2} reached cap ${:.2}",
                    daily_spent_usd, daily_cap
                );
                match mode {
                    GuardMode::Warn => warnings.push(msg),
                    GuardMode::Block => {
                        if block_candidate.is_none() {
                            block_candidate = Some(("daily_budget_cap".to_string(), msg));
                        }
                    }
                    GuardMode::Off => {}
                }
            }
        }
    }

    // 规则 3：重复工具调用死循环侦测（严格锚定连续 N 轮相同工具调用指纹）
    let loop_mode = cfg.effective_loop_mode();
    if loop_mode != GuardMode::Off && next_turn_idx > ignore_loop_until && cfg.loop_threshold >= 2 {
        if let Some((tool_name, streak)) =
            detect_repeated_tool_loop(session_turns, cfg.loop_threshold as usize)
        {
            let msg = format!(
                "Tool loop detected: `{tool_name}` called with identical arguments {streak} turns in a row"
            );
            match loop_mode {
                GuardMode::Warn => warnings.push(msg),
                GuardMode::Block => {
                    if block_candidate.is_none() {
                        block_candidate = Some(("repeated_tool_loop".to_string(), msg));
                    }
                }
                GuardMode::Off => {}
            }
        }
    }

    // 独立持续失血告警：连续 N 轮可避免 Cache Miss 且输入单调膨胀（绝不触发 429 硬拦截）
    if cfg.continuous_bleed_threshold >= 2
        && detect_continuous_cache_bleed(session_turns, cfg.continuous_bleed_threshold as usize)
    {
        warnings.push(format!(
            "Continuous cache bleed: {} consecutive avoidable cache misses with growing context (warn-only)",
            cfg.continuous_bleed_threshold
        ));
    }

    // 检查是否处于临时单次放行（+1 轮）
    if let Some((rule, msg)) = block_candidate {
        if session_override.is_some_and(|o| o.allow_once_remaining > 0) {
            warnings.push(format!("Bypassed `{rule}` via one-time override: {msg}"));
            return PreFlightVerdict {
                blocked: false,
                tripped_rule: Some(rule),
                message: Some(msg),
                warnings,
                consumed_allow_once: true,
            };
        }
        return PreFlightVerdict {
            blocked: true,
            tripped_rule: Some(rule),
            message: Some(msg),
            warnings,
            consumed_allow_once: false,
        };
    }

    PreFlightVerdict {
        blocked: false,
        tripped_rule: None,
        message: None,
        warnings,
        consumed_allow_once: false,
    }
}

/// 检测会话最近 `threshold` 轮是否连续发出完全相同的工具调用指纹。
pub fn detect_repeated_tool_loop(
    turns: &[TurnRecord],
    threshold: usize,
) -> Option<(String, usize)> {
    if turns.len() < threshold {
        return None;
    }
    let tail = &turns[turns.len() - threshold..];
    let first_call = tail.first()?.response_summary.tool_calls.first()?;
    let target_fp = &first_call.fingerprint;
    let all_same = tail.iter().all(|t| {
        t.response_summary
            .tool_calls
            .iter()
            .any(|c| &c.fingerprint == target_fp)
    });
    if all_same {
        Some((first_call.name.clone(), threshold))
    } else {
        None
    }
}

/// 检测连续 `threshold` 轮可避免 Cache Miss 且上下文持续膨胀（独立告警，永不发 429）。
pub fn detect_continuous_cache_bleed(turns: &[TurnRecord], threshold: usize) -> bool {
    if turns.len() < threshold {
        return false;
    }
    let tail = &turns[turns.len() - threshold..];
    let all_avoidable = tail.iter().all(|t| t.cache_status.is_avoidable_miss());
    if !all_avoidable {
        return false;
    }
    tail.windows(2)
        .all(|w| w[1].usage.total_input_tokens() >= w[0].usage.total_input_tokens())
}

/// 按对应供应商协议格式生成标准 HTTP 429 熔断错误体。
pub fn build_tripped_429_body(protocol: WireProtocol, rule_id: &str, message: &str) -> Value {
    match protocol {
        WireProtocol::Anthropic => json!({
            "type": "error",
            "error": {
                "type": "rate_limit_error",
                "message": format!("[Neji Circuit Breaker: {rule_id}] {message}")
            }
        }),
        WireProtocol::OpenaiChat | WireProtocol::OpenaiResponses => json!({
            "error": {
                "message": format!("[Neji Circuit Breaker: {rule_id}] {message}"),
                "type": "neji_circuit_breaker",
                "param": null,
                "code": "rate_limit_exceeded"
            }
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{CacheStatus, CostBreakdown, ResponseSummary, TokenUsage, ToolCallRecord};
    use chrono::Utc;

    #[test]
    fn sorting_tools_preserves_trailing_anthropic_cache_control() {
        let raw = json!({
            "model": "claude-sonnet-4-5",
            "tools": [
                {"name": "zebra", "input_schema": {"type": "object", "properties": {"b": {}, "a": {}}}},
                {"name": "alpha", "input_schema": {"type": "object"}, "cache_control": {"type": "ephemeral", "ttl": "1h"}}
            ],
            "messages": [{"role": "user", "content": "hi"}]
        });
        let cfg = GuardrailConfig {
            stabilize_tools_order: true,
            stabilize_schema_keys: true,
            ..Default::default()
        };
        let out = apply_lossless_rewrites(
            &raw,
            WireProtocol::Anthropic,
            CacheDialect::Anthropic,
            &cfg,
            1024,
        );
        assert!(out.modified);
        let tools = out.body["tools"].as_array().unwrap();
        assert_eq!(tools[0]["name"], "alpha");
        assert!(tools[0].get("cache_control").is_none());
        assert_eq!(tools[1]["name"], "zebra");
        assert_eq!(tools[1]["cache_control"]["ttl"], "1h");
    }

    #[test]
    fn sorting_tools_respects_interior_manual_breakpoints() {
        let raw = json!({
            "model": "claude-sonnet-4-5",
            "tools": [
                {"name": "delta"},
                {"name": "beta", "cache_control": {"type": "ephemeral"}},
                {"name": "gamma"},
                {"name": "alpha"}
            ],
            "messages": []
        });
        let cfg = GuardrailConfig {
            stabilize_tools_order: true,
            ..Default::default()
        };
        let out = apply_lossless_rewrites(
            &raw,
            WireProtocol::Anthropic,
            CacheDialect::Anthropic,
            &cfg,
            1024,
        );
        let names: Vec<&str> = out.body["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        // 第一段 [delta, beta] 内部排序 -> [beta, delta]，断点仍在下标 1；第二段 [gamma, alpha] -> [alpha, gamma]
        assert_eq!(names, vec!["beta", "delta", "alpha", "gamma"]);
        assert!(out.body["tools"][1].get("cache_control").is_some());
    }

    #[test]
    fn auto_breakpoints_respects_four_breakpoint_cap() {
        let big_text = "x".repeat(6000);
        let raw = json!({
            "model": "claude-sonnet-4-5",
            "tools": [{"name": "t1", "description": big_text}],
            "system": "System prompt content",
            "messages": [
                {"role": "user", "content": "turn 1"},
                {"role": "assistant", "content": "reply 1"},
                {"role": "user", "content": "turn 2"}
            ]
        });
        let cfg = GuardrailConfig {
            auto_breakpoints: true,
            auto_breakpoints_dry_run: false,
            ..Default::default()
        };
        let out = apply_lossless_rewrites(
            &raw,
            WireProtocol::Anthropic,
            CacheDialect::Anthropic,
            &cfg,
            1024,
        );
        assert_eq!(out.action.injected_breakpoints, 3);
        let parsed = parse_request(WireProtocol::Anthropic, &out.body, None);
        assert!(parsed.total_breakpoints <= 4);
        assert!(parsed.has_message_breakpoint);
    }

    #[test]
    fn continuous_cache_bleed_warns_but_never_blocks_with_429() {
        let make_miss = |idx: u32, tokens: u64| TurnRecord {
            id: format!("t{idx}"),
            session_id: "s1".into(),
            parent_turn_id: None,
            turn_index: idx,
            created_at: Utc::now(),
            latency_ms: 50,
            first_byte_ms: Some(10),
            protocol: WireProtocol::Anthropic,
            profile: "default".into(),
            model: "claude-sonnet-4-5".into(),
            stream: false,
            status_code: 200,
            usage: TokenUsage {
                uncached_input_tokens: tokens,
                ..Default::default()
            },
            cost: CostBreakdown::default(),
            cache_status: CacheStatus::MissDynamicToken,
            raw_cache_status: CacheStatus::MissDynamicToken,
            expected_cacheable_prefix_tokens: tokens,
            first_divergence: None,
            raw_first_divergence: None,
            raw_refs: vec![],
            sent_refs: vec![],
            response_summary: ResponseSummary::default(),
            tools: vec![],
            guardrail: GuardrailAction::default(),
            fix_prompt: None,
            notes: vec![],
        };
        let turns = vec![
            make_miss(1, 2000),
            make_miss(2, 3000),
            make_miss(3, 4000),
            make_miss(4, 5000),
        ];
        let cfg = GuardrailConfig {
            guard_mode: GuardMode::Block,
            ..Default::default()
        };
        let verdict = evaluate_pre_flight(&cfg, &turns, 1.0, 1.0, true, None);
        assert!(
            !verdict.blocked,
            "持续 Cache Miss 只能告警，绝不能发 429 拦截"
        );
        assert!(verdict
            .warnings
            .iter()
            .any(|w| w.contains("Continuous cache bleed")));
    }

    #[test]
    fn repeated_tool_loop_blocks_when_armed() {
        let make_loop_turn = |idx: u32| TurnRecord {
            id: format!("t{idx}"),
            session_id: "s1".into(),
            parent_turn_id: None,
            turn_index: idx,
            created_at: Utc::now(),
            latency_ms: 50,
            first_byte_ms: Some(10),
            protocol: WireProtocol::Anthropic,
            profile: "default".into(),
            model: "claude-sonnet-4-5".into(),
            stream: false,
            status_code: 200,
            usage: TokenUsage::default(),
            cost: CostBreakdown::default(),
            cache_status: CacheStatus::Hit,
            raw_cache_status: CacheStatus::Hit,
            expected_cacheable_prefix_tokens: 0,
            first_divergence: None,
            raw_first_divergence: None,
            raw_refs: vec![],
            sent_refs: vec![],
            response_summary: ResponseSummary {
                tool_calls: vec![ToolCallRecord {
                    call_id: Some(format!("c{idx}")),
                    name: "run_sql".into(),
                    arguments_json: "{\"q\":\"SELECT 1\"}".into(),
                    fingerprint: "same_fp".into(),
                }],
                ..Default::default()
            },
            tools: vec![],
            guardrail: GuardrailAction::default(),
            fix_prompt: None,
            notes: vec![],
        };
        let turns: Vec<_> = (1..=5).map(make_loop_turn).collect();

        // 开箱默认 Warn 不拦截
        let warn_verdict =
            evaluate_pre_flight(&GuardrailConfig::default(), &turns, 0.5, 0.5, true, None);
        assert!(!warn_verdict.blocked);
        assert!(!warn_verdict.warnings.is_empty());

        // 武装 Block 后拦截
        let block_cfg = GuardrailConfig {
            guard_mode: GuardMode::Block,
            ..Default::default()
        };
        let block_verdict = evaluate_pre_flight(&block_cfg, &turns, 0.5, 0.5, true, None);
        assert!(block_verdict.blocked);
        assert_eq!(
            block_verdict.tripped_rule.as_deref(),
            Some("repeated_tool_loop")
        );
    }
}
