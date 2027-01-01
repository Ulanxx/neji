//! 三协议解析器（Anthropic Messages / OpenAI Chat / OpenAI Responses）与无缓冲 SSE 增量状态机。

use crate::types::{ResponseSummary, TokenUsage, ToolCallRecord, WireProtocol};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

/// 解析后的单段逻辑内容（严格按照供应商真实前缀匹配顺序排列）。
#[derive(Debug, Clone)]
pub struct ParsedSection {
    pub section: String,
    pub index: usize,
    pub label: String,
    pub raw_text: String,
    pub canonical_text: String,
    pub byte_len: usize,
    pub est_tokens: u64,
    pub has_cache_control: bool,
    pub cache_ttl: Option<String>,
}

/// 单个工具定义解析快照。
#[derive(Debug, Clone)]
pub struct RawToolDef {
    pub name: String,
    pub byte_len: usize,
    pub est_tokens: u64,
}

/// 请求侧结构化抽取结果。
#[derive(Debug, Clone)]
pub struct ParsedRequest {
    pub protocol: WireProtocol,
    pub model: String,
    pub stream: bool,
    pub explicit_session_id: Option<String>,
    pub prompt_cache_key: Option<String>,
    pub previous_response_id: Option<String>,
    pub sections: Vec<ParsedSection>,
    pub tools: Vec<RawToolDef>,
    pub total_est_tokens: u64,
    pub first_user_preview: String,
    pub total_breakpoints: usize,
    pub has_message_breakpoint: bool,
}

/// 确定性轻量 Token 估算器（英文 ~4 字节/token，非 ASCII/CJK ~1.5 字节/token）。
/// 仅用于缓存门槛预判与单工具占比拆解；账单始终以上游真实 `usage` 为准。
pub fn estimate_tokens(text: &str) -> u64 {
    if text.is_empty() {
        return 0;
    }
    let mut ascii_bytes = 0usize;
    let mut non_ascii_chars = 0usize;
    for ch in text.chars() {
        if ch.is_ascii() {
            ascii_bytes += 1;
        } else {
            non_ascii_chars += 1;
        }
    }
    let est = (ascii_bytes as f64 / 3.8) + (non_ascii_chars as f64 * 1.3);
    est.ceil().max(1.0) as u64
}

/// 递归对 JSON Object key 按字典序序列化，用于对比两个 JSON 是否仅存在键名顺序漂移。
pub fn canonical_json_string(value: &Value) -> String {
    let normalized = sort_value_keys(value);
    serde_json::to_string(&normalized).unwrap_or_default()
}

/// 递归按字典序重排 JSON Object 键名（绝不改动数组顺序或任何字面值）。
pub fn sort_value_keys(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut sorted: BTreeMap<&String, Value> = BTreeMap::new();
            for (k, v) in map {
                sorted.insert(k, sort_value_keys(v));
            }
            let mut out = Map::new();
            for (k, v) in sorted {
                out.insert(k.clone(), v);
            }
            Value::Object(out)
        }
        Value::Array(arr) => Value::Array(arr.iter().map(sort_value_keys).collect()),
        other => other.clone(),
    }
}

/// 从请求体 JSON 提取按协议真实缓存前缀顺序展开的逻辑段与工具元数据。
pub fn parse_request(
    protocol: WireProtocol,
    body: &Value,
    explicit_session_header: Option<String>,
) -> ParsedRequest {
    let model = body
        .get("model")
        .and_then(|v| v.as_str())
        .unwrap_or("unknown")
        .to_string();
    let stream = body
        .get("stream")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let prompt_cache_key = body
        .get("prompt_cache_key")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let previous_response_id = body
        .get("previous_response_id")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());

    let mut sections = Vec::new();
    let mut tools = Vec::new();
    let mut total_breakpoints = 0usize;
    let mut has_message_breakpoint = false;
    let mut first_user_preview = String::new();

    // 检查 Anthropic 顶层自动缓存参数 `cache_control`
    let top_level_auto_cache = body.get("cache_control").is_some_and(|v| !v.is_null());
    if top_level_auto_cache {
        total_breakpoints += 1;
        has_message_breakpoint = true;
    }

    // 1. 全部三套协议都将 `tools[]` 置于最前（Anthropic 硬性顺序 tools -> system -> messages）
    if let Some(arr) = body.get("tools").and_then(|v| v.as_array()) {
        for (idx, item) in arr.iter().enumerate() {
            let name = extract_tool_name(item).unwrap_or_else(|| format!("tool_{idx}"));
            let raw_text = serde_json::to_string(item).unwrap_or_default();
            let canonical_text = canonical_json_string(item);
            let est = estimate_tokens(&raw_text);
            let (has_cc, ttl) = extract_cache_control(item);
            if has_cc {
                total_breakpoints += 1;
            }
            tools.push(RawToolDef {
                name: name.clone(),
                byte_len: raw_text.len(),
                est_tokens: est,
            });
            sections.push(ParsedSection {
                section: "tools".to_string(),
                index: idx,
                label: format!("tool:{name}"),
                byte_len: raw_text.len(),
                est_tokens: est,
                raw_text,
                canonical_text,
                has_cache_control: has_cc,
                cache_ttl: ttl,
            });
        }
    }

    match protocol {
        WireProtocol::Anthropic => {
            // 2. Anthropic system（可为字符串或 content block 数组）
            if let Some(sys) = body.get("system") {
                match sys {
                    Value::String(s) => {
                        let est = estimate_tokens(s);
                        sections.push(ParsedSection {
                            section: "system".to_string(),
                            index: 0,
                            label: "system[0]".to_string(),
                            byte_len: s.len(),
                            est_tokens: est,
                            raw_text: s.clone(),
                            canonical_text: s.clone(),
                            has_cache_control: false,
                            cache_ttl: None,
                        });
                    }
                    Value::Array(blocks) => {
                        for (idx, blk) in blocks.iter().enumerate() {
                            let raw_text = block_readable_text(blk);
                            let canonical_text = canonical_json_string(blk);
                            let (has_cc, ttl) = extract_cache_control(blk);
                            if has_cc {
                                total_breakpoints += 1;
                            }
                            let est = estimate_tokens(&raw_text);
                            sections.push(ParsedSection {
                                section: "system".to_string(),
                                index: idx,
                                label: format!("system[{idx}]"),
                                byte_len: raw_text.len(),
                                est_tokens: est,
                                raw_text,
                                canonical_text,
                                has_cache_control: has_cc,
                                cache_ttl: ttl,
                            });
                        }
                    }
                    _ => {}
                }
            }

            // 3. Anthropic messages[]
            if let Some(msgs) = body.get("messages").and_then(|v| v.as_array()) {
                for (idx, msg) in msgs.iter().enumerate() {
                    let role = msg
                        .get("role")
                        .and_then(|v| v.as_str())
                        .unwrap_or("unknown");
                    let raw_text = message_readable_text(msg);
                    if first_user_preview.is_empty() && role == "user" {
                        first_user_preview = truncate_preview(&raw_text, 72);
                    }
                    let (has_cc, ttl, count) = count_message_cache_controls(msg);
                    if has_cc {
                        total_breakpoints += count;
                        has_message_breakpoint = true;
                    }
                    let est = estimate_tokens(&raw_text);
                    sections.push(ParsedSection {
                        section: "messages".to_string(),
                        index: idx,
                        label: format!("messages[{idx}]({role})"),
                        byte_len: raw_text.len(),
                        est_tokens: est,
                        raw_text,
                        canonical_text: canonical_json_string(msg),
                        has_cache_control: has_cc,
                        cache_ttl: ttl,
                    });
                }
            }
        }
        WireProtocol::OpenaiChat => {
            if let Some(msgs) = body.get("messages").and_then(|v| v.as_array()) {
                for (idx, msg) in msgs.iter().enumerate() {
                    let role = msg
                        .get("role")
                        .and_then(|v| v.as_str())
                        .unwrap_or("unknown");
                    let raw_text = message_readable_text(msg);
                    if first_user_preview.is_empty() && role == "user" {
                        first_user_preview = truncate_preview(&raw_text, 72);
                    }
                    let (has_cc, ttl, count) = count_message_cache_controls(msg);
                    if has_cc {
                        total_breakpoints += count;
                        if role != "system" && role != "developer" {
                            has_message_breakpoint = true;
                        }
                    }
                    let sec = if role == "system" || role == "developer" {
                        "system"
                    } else {
                        "messages"
                    };
                    let est = estimate_tokens(&raw_text);
                    sections.push(ParsedSection {
                        section: sec.to_string(),
                        index: idx,
                        label: format!("{sec}[{idx}]({role})"),
                        byte_len: raw_text.len(),
                        est_tokens: est,
                        raw_text,
                        canonical_text: canonical_json_string(msg),
                        has_cache_control: has_cc,
                        cache_ttl: ttl,
                    });
                }
            }
        }
        WireProtocol::OpenaiResponses => {
            if let Some(instr) = body.get("instructions").and_then(|v| v.as_str()) {
                let est = estimate_tokens(instr);
                sections.push(ParsedSection {
                    section: "instructions".to_string(),
                    index: 0,
                    label: "instructions".to_string(),
                    byte_len: instr.len(),
                    est_tokens: est,
                    raw_text: instr.to_string(),
                    canonical_text: instr.to_string(),
                    has_cache_control: false,
                    cache_ttl: None,
                });
            }
            if let Some(input) = body.get("input") {
                match input {
                    Value::String(s) => {
                        first_user_preview = truncate_preview(s, 72);
                        let est = estimate_tokens(s);
                        sections.push(ParsedSection {
                            section: "input".to_string(),
                            index: 0,
                            label: "input[0]".to_string(),
                            byte_len: s.len(),
                            est_tokens: est,
                            raw_text: s.clone(),
                            canonical_text: s.clone(),
                            has_cache_control: false,
                            cache_ttl: None,
                        });
                    }
                    Value::Array(items) => {
                        for (idx, item) in items.iter().enumerate() {
                            let role = item
                                .get("role")
                                .or_else(|| item.get("type"))
                                .and_then(|v| v.as_str())
                                .unwrap_or("item");
                            let raw_text = message_readable_text(item);
                            if first_user_preview.is_empty() && role == "user" {
                                first_user_preview = truncate_preview(&raw_text, 72);
                            }
                            let est = estimate_tokens(&raw_text);
                            sections.push(ParsedSection {
                                section: "input".to_string(),
                                index: idx,
                                label: format!("input[{idx}]({role})"),
                                byte_len: raw_text.len(),
                                est_tokens: est,
                                raw_text,
                                canonical_text: canonical_json_string(item),
                                has_cache_control: false,
                                cache_ttl: None,
                            });
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    let total_est_tokens = sections.iter().map(|s| s.est_tokens).sum();
    if first_user_preview.is_empty() {
        first_user_preview = format!("{model} session");
    }

    ParsedRequest {
        protocol,
        model,
        stream,
        explicit_session_id: explicit_session_header,
        prompt_cache_key,
        previous_response_id,
        sections,
        tools,
        total_est_tokens,
        first_user_preview,
        total_breakpoints,
        has_message_breakpoint,
    }
}

pub fn extract_tool_name(item: &Value) -> Option<String> {
    if let Some(name) = item.get("name").and_then(|v| v.as_str()) {
        return Some(name.to_string());
    }
    if let Some(name) = item
        .get("function")
        .and_then(|f| f.get("name"))
        .and_then(|v| v.as_str())
    {
        return Some(name.to_string());
    }
    None
}

pub fn extract_cache_control(item: &Value) -> (bool, Option<String>) {
    match item.get("cache_control") {
        Some(Value::Object(cc)) => {
            let ttl = cc
                .get("ttl")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            (true, ttl)
        }
        _ => (false, None),
    }
}

fn count_message_cache_controls(msg: &Value) -> (bool, Option<String>, usize) {
    let mut count = 0usize;
    let mut ttl = None;
    let (top, top_ttl) = extract_cache_control(msg);
    if top {
        count += 1;
        ttl = top_ttl;
    }
    if let Some(arr) = msg.get("content").and_then(|v| v.as_array()) {
        for blk in arr {
            let (b_cc, b_ttl) = extract_cache_control(blk);
            if b_cc {
                count += 1;
                if b_ttl.is_some() {
                    ttl = b_ttl;
                }
            }
        }
    }
    (count > 0, ttl, count)
}

fn block_readable_text(blk: &Value) -> String {
    if let Some(t) = blk.get("text").and_then(|v| v.as_str()) {
        return t.to_string();
    }
    serde_json::to_string_pretty(blk).unwrap_or_default()
}

fn message_readable_text(msg: &Value) -> String {
    match msg.get("content") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(arr)) => {
            let mut parts = Vec::with_capacity(arr.len());
            for blk in arr {
                if let Some(t) = blk.get("text").and_then(|v| v.as_str()) {
                    parts.push(t.to_string());
                } else {
                    parts.push(serde_json::to_string(blk).unwrap_or_default());
                }
            }
            parts.join("\n")
        }
        _ => serde_json::to_string(msg).unwrap_or_default(),
    }
}

fn truncate_preview(text: &str, max_chars: usize) -> String {
    let clean = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out = String::new();
    for (i, ch) in clean.chars().enumerate() {
        if i >= max_chars {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

/// 生成工具调用指纹（工具名 + 规范化入参 JSON 的 SHA-256，供死循环侦测使用）。
pub fn tool_call_fingerprint(name: &str, arguments_json: &str) -> String {
    let canonical_args = serde_json::from_str::<Value>(arguments_json)
        .map(|v| canonical_json_string(&v))
        .unwrap_or_else(|_| arguments_json.trim().to_string());
    let mut hasher = Sha256::new();
    hasher.update(name.as_bytes());
    hasher.update(b"::");
    hasher.update(canonical_args.as_bytes());
    hex::encode(hasher.finalize())
}

/// 解析非流式 JSON 响应，抽取 TokenUsage、模型回复正文与完整工具调用。
pub fn parse_non_stream_response(
    protocol: WireProtocol,
    body: &Value,
) -> (TokenUsage, ResponseSummary, String) {
    let mut usage = TokenUsage::default();
    let mut summary = ResponseSummary::default();
    let mut text_parts = Vec::new();

    match protocol {
        WireProtocol::Anthropic => {
            summary.response_id = body
                .get("id")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            summary.stop_reason = body
                .get("stop_reason")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            if let Some(u) = body.get("usage") {
                extract_anthropic_usage(u, &mut usage);
            }
            if let Some(content) = body.get("content").and_then(|v| v.as_array()) {
                for blk in content {
                    match blk.get("type").and_then(|v| v.as_str()) {
                        Some("text") => {
                            if let Some(t) = blk.get("text").and_then(|v| v.as_str()) {
                                text_parts.push(t.to_string());
                            }
                        }
                        Some("tool_use") => {
                            let name = blk
                                .get("name")
                                .and_then(|v| v.as_str())
                                .unwrap_or("unknown")
                                .to_string();
                            let call_id = blk
                                .get("id")
                                .and_then(|v| v.as_str())
                                .map(|s| s.to_string());
                            let args = blk
                                .get("input")
                                .map(|v| serde_json::to_string(v).unwrap_or_else(|_| "{}".into()))
                                .unwrap_or_else(|| "{}".into());
                            let fp = tool_call_fingerprint(&name, &args);
                            summary.tool_calls.push(ToolCallRecord {
                                call_id,
                                name,
                                arguments_json: args,
                                fingerprint: fp,
                            });
                        }
                        _ => {}
                    }
                }
            }
        }
        WireProtocol::OpenaiChat => {
            summary.response_id = body
                .get("id")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            if let Some(u) = body.get("usage") {
                extract_openai_chat_usage(u, &mut usage);
            }
            if let Some(choice) = body
                .get("choices")
                .and_then(|v| v.as_array())
                .and_then(|a| a.first())
            {
                summary.stop_reason = choice
                    .get("finish_reason")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());
                if let Some(msg) = choice.get("message") {
                    if let Some(c) = msg.get("content").and_then(|v| v.as_str()) {
                        text_parts.push(c.to_string());
                    }
                    if let Some(tcs) = msg.get("tool_calls").and_then(|v| v.as_array()) {
                        for tc in tcs {
                            let call_id =
                                tc.get("id").and_then(|v| v.as_str()).map(|s| s.to_string());
                            let func = tc.get("function");
                            let name = func
                                .and_then(|f| f.get("name"))
                                .and_then(|v| v.as_str())
                                .unwrap_or("unknown")
                                .to_string();
                            let args = func
                                .and_then(|f| f.get("arguments"))
                                .and_then(|v| v.as_str())
                                .unwrap_or("{}")
                                .to_string();
                            let fp = tool_call_fingerprint(&name, &args);
                            summary.tool_calls.push(ToolCallRecord {
                                call_id,
                                name,
                                arguments_json: args,
                                fingerprint: fp,
                            });
                        }
                    }
                }
            }
        }
        WireProtocol::OpenaiResponses => {
            summary.response_id = body
                .get("id")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            summary.stop_reason = body
                .get("status")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            if let Some(u) = body.get("usage") {
                extract_openai_responses_usage(u, &mut usage);
            }
            if let Some(outputs) = body.get("output").and_then(|v| v.as_array()) {
                for item in outputs {
                    match item.get("type").and_then(|v| v.as_str()) {
                        Some("message") => {
                            if let Some(content) = item.get("content").and_then(|v| v.as_array()) {
                                for c in content {
                                    if let Some(t) = c.get("text").and_then(|v| v.as_str()) {
                                        text_parts.push(t.to_string());
                                    }
                                }
                            }
                        }
                        Some("function_call") => {
                            let call_id = item
                                .get("call_id")
                                .or_else(|| item.get("id"))
                                .and_then(|v| v.as_str())
                                .map(|s| s.to_string());
                            let name = item
                                .get("name")
                                .and_then(|v| v.as_str())
                                .unwrap_or("unknown")
                                .to_string();
                            let args = item
                                .get("arguments")
                                .and_then(|v| v.as_str())
                                .unwrap_or("{}")
                                .to_string();
                            let fp = tool_call_fingerprint(&name, &args);
                            summary.tool_calls.push(ToolCallRecord {
                                call_id,
                                name,
                                arguments_json: args,
                                fingerprint: fp,
                            });
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    (usage, summary, text_parts.join("\n"))
}

fn extract_anthropic_usage(u: &Value, usage: &mut TokenUsage) {
    if let Some(v) = u.get("input_tokens").and_then(|x| x.as_u64()) {
        usage.uncached_input_tokens = v;
    }
    if let Some(v) = u.get("cache_read_input_tokens").and_then(|x| x.as_u64()) {
        usage.cache_read_tokens = v;
    }
    if let Some(v) = u.get("output_tokens").and_then(|x| x.as_u64()) {
        usage.output_tokens = v;
    }
    if let Some(cc) = u.get("cache_creation").and_then(|x| x.as_object()) {
        let e5 = cc
            .get("ephemeral_5m_input_tokens")
            .and_then(|x| x.as_u64())
            .unwrap_or(0);
        let e1h = cc
            .get("ephemeral_1h_input_tokens")
            .and_then(|x| x.as_u64())
            .unwrap_or(0);
        if e5 > 0 || e1h > 0 {
            usage.cache_write_5m_tokens = e5;
            usage.cache_write_1h_tokens = e1h;
            return;
        }
    }
    if let Some(v) = u
        .get("cache_creation_input_tokens")
        .and_then(|x| x.as_u64())
    {
        usage.cache_write_5m_tokens = v;
    }
}

fn extract_openai_chat_usage(u: &Value, usage: &mut TokenUsage) {
    let prompt = u.get("prompt_tokens").and_then(|x| x.as_u64()).unwrap_or(0);
    // 兼容 OpenAI (`prompt_tokens_details.cached_tokens`)、DeepSeek (`prompt_cache_hit_tokens`)
    // 与部分中转站透传的 Anthropic 顶层缓存字段 (`cache_read_input_tokens` / `cache_creation_input_tokens`)
    let cached = u
        .get("prompt_tokens_details")
        .and_then(|d| d.get("cached_tokens"))
        .and_then(|x| x.as_u64())
        .or_else(|| u.get("prompt_cache_hit_tokens").and_then(|x| x.as_u64()))
        .or_else(|| u.get("cache_read_input_tokens").and_then(|x| x.as_u64()))
        .unwrap_or(0);
    let cache_write = u
        .get("prompt_tokens_details")
        .and_then(|d| d.get("cache_write_tokens"))
        .and_then(|x| x.as_u64())
        .or_else(|| {
            u.get("cache_creation_input_tokens")
                .and_then(|x| x.as_u64())
        })
        .unwrap_or(0);
    let completion = u
        .get("completion_tokens")
        .and_then(|x| x.as_u64())
        .unwrap_or(0);
    usage.cache_read_tokens = cached;
    usage.cache_write_5m_tokens = cache_write;
    usage.uncached_input_tokens = prompt.saturating_sub(cached).saturating_sub(cache_write);
    usage.output_tokens = completion;
}

fn extract_openai_responses_usage(u: &Value, usage: &mut TokenUsage) {
    let input = u.get("input_tokens").and_then(|x| x.as_u64()).unwrap_or(0);
    let cached = u
        .get("input_tokens_details")
        .and_then(|d| d.get("cached_tokens"))
        .and_then(|x| x.as_u64())
        .unwrap_or(0);
    let output = u.get("output_tokens").and_then(|x| x.as_u64()).unwrap_or(0);
    usage.cache_read_tokens = cached;
    usage.uncached_input_tokens = input.saturating_sub(cached);
    usage.output_tokens = output;
}

/// 增量 SSE 旁路解析器（从 Byte-Stream Tee 异步消费字节块，零阻塞主转发路径）。
pub struct SseAccumulator {
    protocol: WireProtocol,
    line_buf: String,
    current_event: Option<String>,
    current_data: Vec<String>,
    usage: TokenUsage,
    response_id: Option<String>,
    stop_reason: Option<String>,
    text_buf: String,
    /// 按索引组装流式工具调用分片。
    partial_tools: BTreeMap<usize, PartialTool>,
    /// 按 item_id 组装 Responses API 工具调用分片。
    responses_tools: BTreeMap<String, PartialTool>,
}

#[derive(Default)]
struct PartialTool {
    call_id: Option<String>,
    name: String,
    args_buf: String,
}

impl SseAccumulator {
    pub fn new(protocol: WireProtocol) -> Self {
        Self {
            protocol,
            line_buf: String::new(),
            current_event: None,
            current_data: Vec::new(),
            usage: TokenUsage::default(),
            response_id: None,
            stop_reason: None,
            text_buf: String::new(),
            partial_tools: BTreeMap::new(),
            responses_tools: BTreeMap::new(),
        }
    }

    /// 喂入刚到达的原始 SSE 字节块。
    pub fn push_chunk(&mut self, bytes: &[u8]) {
        let s = String::from_utf8_lossy(bytes);
        self.line_buf.push_str(&s);
        while let Some(pos) = self.line_buf.find('\n') {
            let line = self.line_buf[..pos].trim_end_matches('\r').to_string();
            self.line_buf.drain(..=pos);
            self.process_line(&line);
        }
    }

    fn process_line(&mut self, line: &str) {
        if line.is_empty() {
            self.flush_event();
            return;
        }
        if line.starts_with(':') {
            return;
        }
        if let Some(ev) = line.strip_prefix("event:") {
            self.current_event = Some(ev.trim().to_string());
        } else if let Some(data) = line.strip_prefix("data:") {
            self.current_data.push(data.trim_start().to_string());
        }
    }

    fn flush_event(&mut self) {
        if self.current_data.is_empty() {
            self.current_event = None;
            return;
        }
        let raw_data = self.current_data.join("\n");
        let event_name = self.current_event.take();
        self.current_data.clear();

        if raw_data.trim() == "[DONE]" {
            return;
        }
        let Ok(val) = serde_json::from_str::<Value>(&raw_data) else {
            return;
        };

        match self.protocol {
            WireProtocol::Anthropic => self.handle_anthropic_event(event_name.as_deref(), &val),
            WireProtocol::OpenaiChat => self.handle_openai_chat_event(&val),
            WireProtocol::OpenaiResponses => {
                self.handle_openai_responses_event(event_name.as_deref(), &val)
            }
        }
    }

    fn handle_anthropic_event(&mut self, event_name: Option<&str>, val: &Value) {
        let ev_type = event_name.or_else(|| val.get("type").and_then(|v| v.as_str()));
        match ev_type {
            Some("message_start") => {
                if let Some(msg) = val.get("message") {
                    if let Some(id) = msg.get("id").and_then(|v| v.as_str()) {
                        self.response_id = Some(id.to_string());
                    }
                    if let Some(u) = msg.get("usage") {
                        extract_anthropic_usage(u, &mut self.usage);
                    }
                }
            }
            Some("content_block_start") => {
                let idx = val.get("index").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                if let Some(blk) = val.get("content_block") {
                    match blk.get("type").and_then(|v| v.as_str()) {
                        Some("text") => {
                            if let Some(t) = blk.get("text").and_then(|v| v.as_str()) {
                                self.text_buf.push_str(t);
                            }
                        }
                        Some("tool_use") => {
                            let name = blk
                                .get("name")
                                .and_then(|v| v.as_str())
                                .unwrap_or("unknown")
                                .to_string();
                            let call_id = blk
                                .get("id")
                                .and_then(|v| v.as_str())
                                .map(|s| s.to_string());
                            let init_args = blk
                                .get("input")
                                .filter(|v| v.as_object().is_some_and(|m| !m.is_empty()))
                                .map(|v| serde_json::to_string(v).unwrap_or_default())
                                .unwrap_or_default();
                            self.partial_tools.insert(
                                idx,
                                PartialTool {
                                    call_id,
                                    name,
                                    args_buf: init_args,
                                },
                            );
                        }
                        _ => {}
                    }
                }
            }
            Some("content_block_delta") => {
                let idx = val.get("index").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                if let Some(delta) = val.get("delta") {
                    match delta.get("type").and_then(|v| v.as_str()) {
                        Some("text_delta") => {
                            if let Some(t) = delta.get("text").and_then(|v| v.as_str()) {
                                self.text_buf.push_str(t);
                            }
                        }
                        Some("input_json_delta") => {
                            if let Some(part) = delta.get("partial_json").and_then(|v| v.as_str()) {
                                if let Some(tool) = self.partial_tools.get_mut(&idx) {
                                    tool.args_buf.push_str(part);
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            Some("message_delta") => {
                if let Some(delta) = val.get("delta") {
                    if let Some(sr) = delta.get("stop_reason").and_then(|v| v.as_str()) {
                        self.stop_reason = Some(sr.to_string());
                    }
                }
                if let Some(u) = val.get("usage") {
                    if let Some(out) = u.get("output_tokens").and_then(|v| v.as_u64()) {
                        self.usage.output_tokens = out;
                    }
                }
            }
            _ => {}
        }
    }

    fn handle_openai_chat_event(&mut self, val: &Value) {
        if self.response_id.is_none() {
            self.response_id = val
                .get("id")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
        }
        if let Some(u) = val.get("usage") {
            if !u.is_null() {
                extract_openai_chat_usage(u, &mut self.usage);
            }
        }
        if let Some(choice) = val
            .get("choices")
            .and_then(|v| v.as_array())
            .and_then(|a| a.first())
        {
            if let Some(fr) = choice.get("finish_reason").and_then(|v| v.as_str()) {
                self.stop_reason = Some(fr.to_string());
            }
            if let Some(delta) = choice.get("delta") {
                if let Some(c) = delta.get("content").and_then(|v| v.as_str()) {
                    self.text_buf.push_str(c);
                }
                if let Some(tcs) = delta.get("tool_calls").and_then(|v| v.as_array()) {
                    for tc in tcs {
                        let idx = tc.get("index").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                        let entry = self.partial_tools.entry(idx).or_default();
                        if let Some(id) = tc.get("id").and_then(|v| v.as_str()) {
                            entry.call_id = Some(id.to_string());
                        }
                        if let Some(func) = tc.get("function") {
                            if let Some(name) = func.get("name").and_then(|v| v.as_str()) {
                                entry.name.push_str(name);
                            }
                            if let Some(args) = func.get("arguments").and_then(|v| v.as_str()) {
                                entry.args_buf.push_str(args);
                            }
                        }
                    }
                }
            }
        }
    }

    fn handle_openai_responses_event(&mut self, event_name: Option<&str>, val: &Value) {
        let ev_type = event_name.or_else(|| val.get("type").and_then(|v| v.as_str()));
        match ev_type {
            Some("response.created") => {
                if let Some(id) = val
                    .get("response")
                    .and_then(|r| r.get("id"))
                    .and_then(|v| v.as_str())
                {
                    self.response_id = Some(id.to_string());
                }
            }
            Some("response.output_text.delta") => {
                if let Some(delta) = val.get("delta").and_then(|v| v.as_str()) {
                    self.text_buf.push_str(delta);
                }
            }
            Some("response.output_item.added") => {
                if let Some(item) = val.get("item") {
                    if item.get("type").and_then(|v| v.as_str()) == Some("function_call") {
                        let item_id = item
                            .get("id")
                            .or_else(|| item.get("call_id"))
                            .and_then(|v| v.as_str())
                            .unwrap_or("fc_0")
                            .to_string();
                        let call_id = item
                            .get("call_id")
                            .or_else(|| item.get("id"))
                            .and_then(|v| v.as_str())
                            .map(|s| s.to_string());
                        let name = item
                            .get("name")
                            .and_then(|v| v.as_str())
                            .unwrap_or("unknown")
                            .to_string();
                        let init_args = item
                            .get("arguments")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();
                        self.responses_tools.insert(
                            item_id,
                            PartialTool {
                                call_id,
                                name,
                                args_buf: init_args,
                            },
                        );
                    }
                }
            }
            Some("response.function_call_arguments.delta") => {
                let item_id = val
                    .get("item_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("fc_0")
                    .to_string();
                if let Some(delta) = val.get("delta").and_then(|v| v.as_str()) {
                    if let Some(t) = self.responses_tools.get_mut(&item_id) {
                        t.args_buf.push_str(delta);
                    }
                }
            }
            Some("response.completed") => {
                if let Some(resp) = val.get("response") {
                    if let Some(id) = resp.get("id").and_then(|v| v.as_str()) {
                        self.response_id = Some(id.to_string());
                    }
                    if let Some(st) = resp.get("status").and_then(|v| v.as_str()) {
                        self.stop_reason = Some(st.to_string());
                    }
                    if let Some(u) = resp.get("usage") {
                        extract_openai_responses_usage(u, &mut self.usage);
                    }
                }
            }
            _ => {}
        }
    }

    /// 流结束后汇总产出标准化用量、工具调用与完整回复文本。
    pub fn finalize(mut self) -> (TokenUsage, ResponseSummary, String) {
        if !self.line_buf.trim().is_empty() {
            let tail = std::mem::take(&mut self.line_buf);
            self.process_line(tail.trim_end_matches('\r'));
        }
        self.flush_event();

        let mut tool_calls = Vec::new();
        for (_, pt) in self.partial_tools {
            let args = if pt.args_buf.trim().is_empty() {
                "{}".to_string()
            } else {
                pt.args_buf
            };
            let fp = tool_call_fingerprint(&pt.name, &args);
            tool_calls.push(ToolCallRecord {
                call_id: pt.call_id,
                name: pt.name,
                arguments_json: args,
                fingerprint: fp,
            });
        }
        for (_, pt) in self.responses_tools {
            let args = if pt.args_buf.trim().is_empty() {
                "{}".to_string()
            } else {
                pt.args_buf
            };
            let fp = tool_call_fingerprint(&pt.name, &args);
            tool_calls.push(ToolCallRecord {
                call_id: pt.call_id,
                name: pt.name,
                arguments_json: args,
                fingerprint: fp,
            });
        }

        let summary = ResponseSummary {
            response_id: self.response_id,
            stop_reason: self.stop_reason,
            text_blob_hash: None,
            tool_calls,
        };

        (self.usage, summary, self.text_buf)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_anthropic_sse_with_usage_and_tool_use() {
        let mut acc = SseAccumulator::new(WireProtocol::Anthropic);
        let stream = concat!(
            "event: message_start\n",
            "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"usage\":{\"input_tokens\":120,\"cache_creation_input_tokens\":0,\"cache_read_input_tokens\":38400,\"output_tokens\":1}}}\n\n",
            "event: content_block_start\n",
            "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"Checking \"}}\n\n",
            "event: content_block_delta\n",
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"files.\"}}\n\n",
            "event: content_block_start\n",
            "data: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"tool_use\",\"id\":\"tu_1\",\"name\":\"mcp__github__list_issues\",\"input\":{}}}\n\n",
            "event: content_block_delta\n",
            "data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"repo\\\":\\\"neji\\\"}\"}}\n\n",
            "event: message_delta\n",
            "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"},\"usage\":{\"output_tokens\":42}}\n\n",
        );
        // 故意按小字节块切分测试跨帧拼接
        for chunk in stream.as_bytes().chunks(17) {
            acc.push_chunk(chunk);
        }
        let (usage, summary, text) = acc.finalize();
        assert_eq!(usage.uncached_input_tokens, 120);
        assert_eq!(usage.cache_read_tokens, 38400);
        assert_eq!(usage.output_tokens, 42);
        assert_eq!(text, "Checking files.");
        assert_eq!(summary.tool_calls.len(), 1);
        assert_eq!(summary.tool_calls[0].name, "mcp__github__list_issues");
        assert_eq!(summary.tool_calls[0].arguments_json, "{\"repo\":\"neji\"}");
    }

    #[test]
    fn parses_openai_responses_sse_and_request_order() {
        let req = json!({
            "model": "gpt-5.4",
            "previous_response_id": "resp_prev",
            "tools": [{"type": "function", "name": "read_file", "parameters": {"type": "object"}}],
            "instructions": "You are Neji.",
            "input": [{"role": "user", "content": "Hello"}]
        });
        let parsed = parse_request(WireProtocol::OpenaiResponses, &req, None);
        assert_eq!(parsed.previous_response_id.as_deref(), Some("resp_prev"));
        assert_eq!(parsed.sections[0].section, "tools");
        assert_eq!(parsed.sections[1].section, "instructions");
        assert_eq!(parsed.sections[2].section, "input");

        let mut acc = SseAccumulator::new(WireProtocol::OpenaiResponses);
        let sse = concat!(
            "event: response.output_text.delta\n",
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"Hi!\"}\n\n",
            "event: response.completed\n",
            "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_2\",\"status\":\"completed\",\"usage\":{\"input_tokens\":10000,\"output_tokens\":88,\"input_tokens_details\":{\"cached_tokens\":8960}}}}\n\n",
        );
        acc.push_chunk(sse.as_bytes());
        let (usage, summary, text) = acc.finalize();
        assert_eq!(summary.response_id.as_deref(), Some("resp_2"));
        assert_eq!(usage.cache_read_tokens, 8960);
        assert_eq!(usage.uncached_input_tokens, 1040);
        assert_eq!(usage.output_tokens, 88);
        assert_eq!(text, "Hi!");
    }

    #[test]
    fn parses_deepseek_and_relay_chat_cache_fields() {
        let deepseek_body = json!({
            "id": "chatcmpl_ds",
            "choices": [{"finish_reason": "stop", "message": {"content": "ok"}}],
            "usage": {
                "prompt_tokens": 2200,
                "completion_tokens": 20,
                "prompt_cache_hit_tokens": 1792
            }
        });
        let (usage, _, _) = parse_non_stream_response(WireProtocol::OpenaiChat, &deepseek_body);
        assert_eq!(usage.cache_read_tokens, 1792);
        assert_eq!(usage.uncached_input_tokens, 408);
        assert_eq!(usage.output_tokens, 20);
    }
}
