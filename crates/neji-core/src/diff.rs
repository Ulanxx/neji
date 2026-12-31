//! 双轨 Prefix Diff 归因引擎、全 11 类 CacheStatus 分类器与 Fix Prompt 生成器。

use crate::protocol::{canonical_json_string, ParsedRequest, ParsedSection};
use crate::storage::Store;
use crate::types::{CacheStatus, FirstDivergence, SectionRef, TokenUsage, WireProtocol};
use chrono::{DateTime, Utc};
use regex::Regex;
use std::collections::BTreeSet;
use std::sync::OnceLock;

/// 单轨（`sent` 或 `raw`）的 Prefix Diff 与缓存状态判定输出。
#[derive(Debug, Clone)]
pub struct DiffAnalysis {
    pub status: CacheStatus,
    pub expected_cacheable_prefix_tokens: u64,
    pub first_divergence: Option<FirstDivergence>,
    pub fix_prompt: Option<String>,
    pub note: Option<String>,
}

/// 将 `ParsedSection` 写入去重内容寻址 Blob 存储，产出轻量化 `SectionRef`。
pub fn persist_sections(store: &Store, sections: &[ParsedSection]) -> Vec<SectionRef> {
    sections
        .iter()
        .map(|s| {
            let hash = store
                .put_blob(s.raw_text.as_bytes())
                .unwrap_or_else(|_| String::new());
            SectionRef {
                section: s.section.clone(),
                index: s.index,
                label: s.label.clone(),
                blob_hash: hash,
                byte_len: s.byte_len,
                est_tokens: s.est_tokens,
                has_cache_control: s.has_cache_control,
                cache_ttl: s.cache_ttl.clone(),
            }
        })
        .collect()
}

/// 对当前轮次（相对上一轮 `prev_refs`）执行字节/行级首次分叉定位与 11 类 CacheStatus 归因。
#[allow(clippy::too_many_arguments)]
pub fn analyze_turn_diff(
    store: &Store,
    protocol: WireProtocol,
    model: &str,
    min_cacheable_tokens: u64,
    default_ttl_secs: u64,
    is_new_session: bool,
    prev_turn_at: Option<DateTime<Utc>>,
    prev_actual_input_tokens: Option<u64>,
    prev_refs: Option<&[SectionRef]>,
    cur_parsed: &ParsedRequest,
    cur_refs: &[SectionRef],
    usage: &TokenUsage,
    is_raw_track: bool,
) -> DiffAnalysis {
    let total_input = usage.total_input_tokens().max(cur_parsed.total_est_tokens);

    // 1. 首轮冷启动或低于供应商缓存最低门槛 -> 绝不记浪费
    if is_new_session || prev_refs.is_none() || total_input < min_cacheable_tokens {
        let note = if is_new_session && usage.cache_read_tokens > 0 {
            Some(format!(
                "Cold start reused {} cached tokens from global prefix cache.",
                usage.cache_read_tokens
            ))
        } else {
            None
        };
        return DiffAnalysis {
            status: CacheStatus::ColdStart,
            expected_cacheable_prefix_tokens: 0,
            first_divergence: None,
            fix_prompt: None,
            note,
        };
    }

    let prev = prev_refs.unwrap();
    let prev_total_tokens: u64 = prev.iter().map(|r| r.est_tokens).sum();

    // 2. 逐段按协议前缀顺序比对，寻找最早发生字节差异的段
    let mut matched_prefix_tokens = 0u64;
    let mut first_diff_idx: Option<usize> = None;
    let compare_len = prev.len().min(cur_refs.len());

    for i in 0..compare_len {
        let p = &prev[i];
        let c = &cur_refs[i];
        if p.section == c.section && p.blob_hash == c.blob_hash {
            matched_prefix_tokens += c.est_tokens;
        } else {
            first_diff_idx = Some(i);
            break;
        }
    }

    // 处理前缀完全一致但历史被截短（cur_refs.len() < prev.len()）的情况
    let history_truncated = first_diff_idx.is_none() && cur_refs.len() < prev.len();
    // 理论可缓存前缀优先采用上一轮上游真实结算的输入 token 基线，回退到本地估算值
    let prev_baseline = prev_actual_input_tokens
        .filter(|&v| v > 0)
        .unwrap_or(prev_total_tokens);
    let expected_cacheable_prefix = prev_baseline.min(total_input);

    // 3. 若发生前缀分叉，精确定位行号、JSON Path 与根因分类
    if let Some(div_idx) = first_diff_idx {
        let p_ref = &prev[div_idx];
        let c_ref = &cur_refs[div_idx];
        let prev_text = store
            .get_blob_text(&p_ref.blob_hash)
            .ok()
            .flatten()
            .unwrap_or_default();
        let cur_text = cur_parsed
            .sections
            .get(div_idx)
            .map(|s| s.raw_text.clone())
            .unwrap_or_default();

        let invalidated_suffix = prev_total_tokens.saturating_sub(matched_prefix_tokens);
        let (status, divergence) = classify_divergence(
            store,
            prev,
            cur_refs,
            div_idx,
            p_ref,
            c_ref,
            &prev_text,
            &cur_text,
            invalidated_suffix,
        );

        // 若已命中的稳定前缀已占预期可缓存前缀的 80% 以上（例如仅末尾极短新输入不同），判定为正常 Hit
        let raw_prefix_mostly_matched = is_raw_track
            && expected_cacheable_prefix >= min_cacheable_tokens
            && matched_prefix_tokens as f64 >= prev_total_tokens.max(1) as f64 * 0.80;
        let sent_cache_mostly_hit = !is_raw_track
            && expected_cacheable_prefix >= min_cacheable_tokens
            && usage.cache_read_tokens as f64 >= expected_cacheable_prefix as f64 * 0.80;
        if sent_cache_mostly_hit || raw_prefix_mostly_matched {
            return DiffAnalysis {
                status: CacheStatus::Hit,
                expected_cacheable_prefix_tokens: expected_cacheable_prefix,
                first_divergence: None,
                fix_prompt: None,
                note: None,
            };
        }

        let fix_prompt = build_fix_prompt(
            protocol,
            model,
            status,
            Some(&divergence),
            expected_cacheable_prefix,
        );
        return DiffAnalysis {
            status,
            expected_cacheable_prefix_tokens: expected_cacheable_prefix,
            first_divergence: Some(divergence),
            fix_prompt: Some(fix_prompt),
            note: None,
        };
    }

    // 历史被中部截断（cur 比 prev 更短）
    if history_truncated {
        let div_idx = cur_refs.len();
        let p_ref = &prev[div_idx];
        let prev_text = store
            .get_blob_text(&p_ref.blob_hash)
            .ok()
            .flatten()
            .unwrap_or_default();
        let div = FirstDivergence {
            section: p_ref.section.clone(),
            item_index: p_ref.index,
            json_path: format!("{}[{}]", p_ref.section, p_ref.index),
            line_no: 1,
            before_excerpt: excerpt(&prev_text, 160),
            after_excerpt: "<removed / truncated>".to_string(),
            invalidated_suffix_tokens: prev_total_tokens.saturating_sub(matched_prefix_tokens),
            pattern_hint: Some("history_truncated".to_string()),
        };
        let fix = build_fix_prompt(
            protocol,
            model,
            CacheStatus::MissHistoryMutated,
            Some(&div),
            expected_cacheable_prefix,
        );
        return DiffAnalysis {
            status: CacheStatus::MissHistoryMutated,
            expected_cacheable_prefix_tokens: expected_cacheable_prefix,
            first_divergence: Some(div),
            fix_prompt: Some(fix),
            note: None,
        };
    }

    // 4. 前缀字节 100% 一致！接下来基于协议断点、TTL 与上游真实 cache_read 判定最终状态
    if is_raw_track {
        // 入站 raw 轨道：检查 Anthropic 缺失或部分断点（即使 sent 轨道被护栏补齐了断点，这里依然能识别源码缺断点）
        if protocol == WireProtocol::Anthropic && expected_cacheable_prefix >= min_cacheable_tokens
        {
            if cur_parsed.total_breakpoints == 0 {
                let fix = build_fix_prompt(
                    protocol,
                    model,
                    CacheStatus::MissMissingBreakpoint,
                    None,
                    expected_cacheable_prefix,
                );
                return DiffAnalysis {
                    status: CacheStatus::MissMissingBreakpoint,
                    expected_cacheable_prefix_tokens: expected_cacheable_prefix,
                    first_divergence: None,
                    fix_prompt: Some(fix),
                    note: None,
                };
            }
            // 检查部分断点：只有 tools/system 断点，缺少对话历史滑动断点且历史已超门槛
            let msg_prefix_tokens: u64 = prev
                .iter()
                .filter(|r| r.section == "messages")
                .map(|r| r.est_tokens)
                .sum();
            if !cur_parsed.has_message_breakpoint && msg_prefix_tokens >= min_cacheable_tokens {
                let fix = build_fix_prompt(
                    protocol,
                    model,
                    CacheStatus::MissPartialBreakpoint,
                    None,
                    expected_cacheable_prefix,
                );
                return DiffAnalysis {
                    status: CacheStatus::MissPartialBreakpoint,
                    expected_cacheable_prefix_tokens: expected_cacheable_prefix,
                    first_divergence: None,
                    fix_prompt: Some(fix),
                    note: None,
                };
            }
        }
        return DiffAnalysis {
            status: CacheStatus::Hit,
            expected_cacheable_prefix_tokens: expected_cacheable_prefix,
            first_divergence: None,
            fix_prompt: None,
            note: None,
        };
    }

    // 4b. 出站 sent 轨道：核对上游真实 `usage.cache_read_tokens`
    if expected_cacheable_prefix < min_cacheable_tokens {
        return DiffAnalysis {
            status: CacheStatus::ColdStart,
            expected_cacheable_prefix_tokens: expected_cacheable_prefix,
            first_divergence: None,
            fix_prompt: None,
            note: None,
        };
    }

    let hit_ratio_vs_expected =
        usage.cache_read_tokens as f64 / expected_cacheable_prefix.max(1) as f64;
    if hit_ratio_vs_expected >= 0.80 {
        return DiffAnalysis {
            status: CacheStatus::Hit,
            expected_cacheable_prefix_tokens: expected_cacheable_prefix,
            first_divergence: None,
            fix_prompt: None,
            note: None,
        };
    }

    // 优先检查 Anthropic 断点缺失 / 部分断点
    if protocol == WireProtocol::Anthropic {
        if cur_parsed.total_breakpoints == 0
            && usage.cache_read_tokens == 0
            && usage.total_cache_write_tokens() == 0
        {
            let fix = build_fix_prompt(
                protocol,
                model,
                CacheStatus::MissMissingBreakpoint,
                None,
                expected_cacheable_prefix,
            );
            return DiffAnalysis {
                status: CacheStatus::MissMissingBreakpoint,
                expected_cacheable_prefix_tokens: expected_cacheable_prefix,
                first_divergence: None,
                fix_prompt: Some(fix),
                note: None,
            };
        }

        // 部分断点：cache_read > 0（tools/system 命中），但漏打了 messages 滑动断点导致历史未命中
        if usage.cache_read_tokens > 0 && !cur_parsed.has_message_breakpoint {
            let msg_prefix_tokens: u64 = prev
                .iter()
                .filter(|r| r.section == "messages")
                .map(|r| r.est_tokens)
                .sum();
            if msg_prefix_tokens >= min_cacheable_tokens / 2 {
                let fix = build_fix_prompt(
                    protocol,
                    model,
                    CacheStatus::MissPartialBreakpoint,
                    None,
                    expected_cacheable_prefix,
                );
                return DiffAnalysis {
                    status: CacheStatus::MissPartialBreakpoint,
                    expected_cacheable_prefix_tokens: expected_cacheable_prefix,
                    first_divergence: None,
                    fix_prompt: Some(fix),
                    note: Some(format!(
                        "Partial breakpoint: only {} tokens cached (tools/system), missing sliding breakpoint on {} message history tokens.",
                        usage.cache_read_tokens, msg_prefix_tokens
                    )),
                };
            }
        }
    }

    // 检查是否因时间间隔超出 TTL 自然过期（不计代码浪费、不卡 CI）
    let effective_ttl = detect_declared_ttl_secs(cur_refs).unwrap_or(default_ttl_secs);
    if let Some(prev_at) = prev_turn_at {
        let elapsed_secs = (Utc::now() - prev_at).num_seconds().max(0) as u64;
        if elapsed_secs > effective_ttl {
            let hint = if elapsed_secs <= 3600 && effective_ttl <= 300 {
                format!(
                    "Prefix identical, but {}s elapsed (> {}s TTL). Consider 1h TTL if pauses of 5-60 min are frequent.",
                    elapsed_secs, effective_ttl
                )
            } else {
                format!(
                    "Prefix identical, expired naturally after {}s (> {}s TTL).",
                    elapsed_secs, effective_ttl
                )
            };
            return DiffAnalysis {
                status: CacheStatus::MissTtlExpired,
                expected_cacheable_prefix_tokens: expected_cacheable_prefix,
                first_divergence: None,
                fix_prompt: None,
                note: Some(hint),
            };
        }
    }

    // 前缀字节 100% 一致且未超 TTL，但上游未命中 -> 非代码故障的上游节点分片/驱逐（绝不制造假红柱）
    let eviction_note = match protocol {
        WireProtocol::OpenaiChat | WireProtocol::OpenaiResponses => {
            "Prefix bytes are 100% identical within TTL, but upstream returned low/zero cached_tokens (likely server shard routing or eviction). Adding a stable `prompt_cache_key` can improve shard affinity.".to_string()
        }
        WireProtocol::Anthropic => {
            "Prefix bytes are 100% identical within TTL, but upstream returned lower-than-expected cache_read_input_tokens (likely server-side cache eviction).".to_string()
        }
    };
    DiffAnalysis {
        status: CacheStatus::MissUpstreamEvicted,
        expected_cacheable_prefix_tokens: expected_cacheable_prefix,
        first_divergence: None,
        fix_prompt: None,
        note: Some(eviction_note),
    }
}

#[allow(clippy::too_many_arguments)]
fn classify_divergence(
    store: &Store,
    prev_all: &[SectionRef],
    cur_all: &[SectionRef],
    div_idx: usize,
    p_ref: &SectionRef,
    c_ref: &SectionRef,
    prev_text: &str,
    cur_text: &str,
    invalidated_suffix: u64,
) -> (CacheStatus, FirstDivergence) {
    // A. 检查 tools 段：先判断是否是纯顺序漂移或 JSON Schema 键名顺序漂移（100% 可无损修复）
    if p_ref.section == "tools" && c_ref.section == "tools" {
        let prev_tools: Vec<&SectionRef> =
            prev_all.iter().filter(|r| r.section == "tools").collect();
        let cur_tools: Vec<&SectionRef> = cur_all.iter().filter(|r| r.section == "tools").collect();

        if prev_tools.len() == cur_tools.len() {
            // 比较 canonical JSON 集合是否完全相等（说明只是 tool 数组顺序或 schema object key 顺序变了）
            let prev_canon: BTreeSet<String> = prev_tools
                .iter()
                .map(|r| canonicalize_blob(store, &r.blob_hash))
                .collect();
            let cur_canon: BTreeSet<String> = cur_tools
                .iter()
                .map(|r| canonicalize_blob(store, &r.blob_hash))
                .collect();

            if prev_canon == cur_canon {
                let is_order_shift = p_ref.label != c_ref.label;
                let (line_no, before_line, after_line) = first_differing_line(prev_text, cur_text);
                return (
                    CacheStatus::MissKeyOrToolOrder,
                    FirstDivergence {
                        section: "tools".to_string(),
                        item_index: c_ref.index,
                        json_path: format!("tools[{}]", c_ref.index),
                        line_no,
                        before_excerpt: if is_order_shift {
                            format!("{} (was at tools[{}])", p_ref.label, p_ref.index)
                        } else {
                            before_line
                        },
                        after_excerpt: if is_order_shift {
                            format!("{} (moved to tools[{}])", c_ref.label, c_ref.index)
                        } else {
                            after_line
                        },
                        invalidated_suffix_tokens: invalidated_suffix,
                        pattern_hint: Some(if is_order_shift {
                            "tool_array_order".to_string()
                        } else {
                            "schema_key_order".to_string()
                        }),
                    },
                );
            }
        }

        let (line_no, before_line, after_line) = first_differing_line(prev_text, cur_text);
        return (
            CacheStatus::MissToolSchemaDrift,
            FirstDivergence {
                section: "tools".to_string(),
                item_index: c_ref.index,
                json_path: format!("tools[{}] ({})", c_ref.index, c_ref.label),
                line_no,
                before_excerpt: before_line,
                after_excerpt: after_line,
                invalidated_suffix_tokens: invalidated_suffix,
                pattern_hint: Some(c_ref.label.clone()),
            },
        );
    }

    // B. 跨段错位（例如新增或删掉了 tools / system 段）
    if p_ref.section != c_ref.section {
        let status = if p_ref.section == "tools" || c_ref.section == "tools" {
            CacheStatus::MissToolSchemaDrift
        } else {
            CacheStatus::MissOther
        };
        return (
            status,
            FirstDivergence {
                section: c_ref.section.clone(),
                item_index: div_idx,
                json_path: format!("{}[{}]", c_ref.section, c_ref.index),
                line_no: 1,
                before_excerpt: format!("section `{}` ({})", p_ref.section, p_ref.label),
                after_excerpt: format!("section `{}` ({})", c_ref.section, c_ref.label),
                invalidated_suffix_tokens: invalidated_suffix,
                pattern_hint: Some("section_shift".to_string()),
            },
        );
    }

    // C. 同段内文本/JSON 差异：定位精确行号，并检测高频动态模式（时间戳 / UUID / RequestID）
    let (line_no, before_line, after_line) = first_differing_line(prev_text, cur_text);
    let json_path = format!("{}[{}]", c_ref.section, c_ref.index);

    if let Some(pattern) = detect_dynamic_token(&before_line, &after_line) {
        return (
            CacheStatus::MissDynamicToken,
            FirstDivergence {
                section: c_ref.section.clone(),
                item_index: c_ref.index,
                json_path,
                line_no,
                before_excerpt: before_line,
                after_excerpt: after_line,
                invalidated_suffix_tokens: invalidated_suffix,
                pattern_hint: Some(pattern.to_string()),
            },
        );
    }

    // D. 若发生在历史 messages/input 段内部修改（非末尾追加），归类为 History Mutated
    if c_ref.section == "messages" || c_ref.section == "input" {
        return (
            CacheStatus::MissHistoryMutated,
            FirstDivergence {
                section: c_ref.section.clone(),
                item_index: c_ref.index,
                json_path,
                line_no,
                before_excerpt: before_line,
                after_excerpt: after_line,
                invalidated_suffix_tokens: invalidated_suffix,
                pattern_hint: Some("history_mutated".to_string()),
            },
        );
    }

    (
        CacheStatus::MissOther,
        FirstDivergence {
            section: c_ref.section.clone(),
            item_index: c_ref.index,
            json_path,
            line_no,
            before_excerpt: before_line,
            after_excerpt: after_line,
            invalidated_suffix_tokens: invalidated_suffix,
            pattern_hint: None,
        },
    )
}

fn canonicalize_blob(store: &Store, hash: &str) -> String {
    let raw = store.get_blob_text(hash).ok().flatten().unwrap_or_default();
    serde_json::from_str::<serde_json::Value>(&raw)
        .map(|mut v| {
            // 比较工具定义语义等价性时忽略末尾随动挂上的 `cache_control` 标记
            if let Some(obj) = v.as_object_mut() {
                obj.remove("cache_control");
            }
            canonical_json_string(&v)
        })
        .unwrap_or(raw)
}

fn detect_declared_ttl_secs(refs: &[SectionRef]) -> Option<u64> {
    for r in refs.iter().rev() {
        if let Some(ttl) = &r.cache_ttl {
            if ttl == "1h" {
                return Some(3600);
            }
            if ttl == "5m" {
                return Some(300);
            }
        }
    }
    None
}

/// 逐行比对两段文本，返回 (1-indexed 首次不同行号, 旧行节选, 新行节选)。
pub fn first_differing_line(before: &str, after: &str) -> (usize, String, String) {
    let b_lines: Vec<&str> = before.lines().collect();
    let a_lines: Vec<&str> = after.lines().collect();
    let max_len = b_lines.len().max(a_lines.len()).max(1);
    for i in 0..max_len {
        let bl = b_lines.get(i).copied().unwrap_or("");
        let al = a_lines.get(i).copied().unwrap_or("");
        if bl != al {
            return (i + 1, excerpt(bl, 220), excerpt(al, 220));
        }
    }
    (1, excerpt(before, 220), excerpt(after, 220))
}

fn excerpt(s: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i >= max_chars {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

/// 识别高频打穿缓存的动态模式（ISO 时间戳、日期时间、Unix 秒/毫秒、UUID、Request ID）。
fn detect_dynamic_token(before: &str, after: &str) -> Option<&'static str> {
    static RE_ISO: OnceLock<Regex> = OnceLock::new();
    static RE_TIME: OnceLock<Regex> = OnceLock::new();
    static RE_UUID: OnceLock<Regex> = OnceLock::new();
    static RE_UNIX: OnceLock<Regex> = OnceLock::new();
    static RE_REQID: OnceLock<Regex> = OnceLock::new();

    let iso = RE_ISO.get_or_init(|| {
        Regex::new(r"\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}(:\d{2})?(\.\d+)?(Z|[+-]\d{2}:?\d{2})?")
            .unwrap()
    });
    if iso.is_match(before) && iso.is_match(after) {
        return Some("timestamp");
    }

    let time = RE_TIME.get_or_init(|| Regex::new(r"\b\d{2}:\d{2}:\d{2}\b").unwrap());
    if time.is_match(before) && time.is_match(after) {
        return Some("clock_time");
    }

    let uuid = RE_UUID.get_or_init(|| {
        Regex::new(r"(?i)\b[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\b").unwrap()
    });
    if uuid.is_match(before) && uuid.is_match(after) {
        return Some("uuid");
    }

    let unix = RE_UNIX.get_or_init(|| Regex::new(r"\b17\d{8}(\d{3})?\b").unwrap());
    if unix.is_match(before) && unix.is_match(after) {
        return Some("unix_timestamp");
    }

    let reqid = RE_REQID.get_or_init(|| {
        Regex::new(r"(?i)(req|request|trace|nonce|turn)[_-]?id\s*[:=]\s*[A-Za-z0-9_-]{6,}").unwrap()
    });
    if reqid.is_match(before) && reqid.is_match(after) {
        return Some("request_id");
    }

    None
}

/// 生成可直接粘贴给 Coding Agent（Claude Code / Codex）修复源码的结构化 Fix Prompt。
fn build_fix_prompt(
    protocol: WireProtocol,
    model: &str,
    status: CacheStatus,
    div: Option<&FirstDivergence>,
    prefix_tokens: u64,
) -> String {
    let mut out = format!(
        "Prompt cache miss diagnosed by Neji ({} · {} · ~{} cacheable prefix tokens):\n- Root cause: `{}`\n",
        protocol.as_str(),
        model,
        prefix_tokens,
        status.as_str()
    );
    if let Some(d) = div {
        out.push_str(&format!(
            "- First divergence: `{}` line {} (~{} suffix tokens invalidated)\n- Before: `{}`\n- After:  `{}`\n",
            d.json_path, d.line_no, d.invalidated_suffix_tokens, d.before_excerpt, d.after_excerpt
        ));
    }
    let guidance = match status {
        CacheStatus::MissDynamicToken => {
            "Fix: Remove volatile values (timestamps, UUIDs, request IDs) from the static prefix (`system` / `tools` / early messages). Pass dynamic timestamps in the final user turn instead, or round dates to day granularity."
        }
        CacheStatus::MissKeyOrToolOrder => {
            "Fix: Sort `tools` deterministically by tool name and serialize JSON schema object keys in sorted order before sending requests (you can also enable Neji's Lossless Cache Stabilizer immediately)."
        }
        CacheStatus::MissMissingBreakpoint => {
            "Fix: Add Anthropic `cache_control: {\"type\": \"ephemeral\"}` breakpoints on the last tool, last system block, and the penultimate conversation message (max 4 breakpoints)."
        }
        CacheStatus::MissPartialBreakpoint => {
            "Fix: Keep existing tools/system breakpoints and add a sliding `cache_control: {\"type\": \"ephemeral\"}` breakpoint on the penultimate message so multi-turn conversation history hits the prompt cache."
        }
        CacheStatus::MissToolSchemaDrift => {
            "Fix: Keep the `tools` catalog static across turns in a session. Avoid dynamically mutating, injecting, or removing tool schemas mid-conversation."
        }
        CacheStatus::MissHistoryMutated => {
            "Fix: Keep conversation `messages` strictly append-only during a session. Avoid rewriting, pruning, or reordering earlier messages in-place."
        }
        _ => "Fix: Stabilize the diverging prefix block shown above so consecutive turns share an identical byte-for-byte prefix.",
    };
    out.push_str(guidance);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::parse_request;
    use chrono::Duration;
    use serde_json::json;

    #[test]
    fn detects_dynamic_timestamp_at_exact_line_number() {
        let store = Store::new_ephemeral();
        let pad = "Static guideline paragraph. ".repeat(300);
        let req1 = json!({
            "model": "claude-sonnet-4-5",
            "system": format!("Line 1: Policy\nLine 2: Rules\nCurrent time: 2026-12-31T21:00:01Z\n{pad}"),
            "messages": [{"role": "user", "content": "step 1"}]
        });
        let req2 = json!({
            "model": "claude-sonnet-4-5",
            "system": format!("Line 1: Policy\nLine 2: Rules\nCurrent time: 2026-12-31T21:00:09Z\n{pad}"),
            "messages": [
                {"role": "user", "content": "step 1"},
                {"role": "assistant", "content": "ok"},
                {"role": "user", "content": "step 2"}
            ]
        });
        let p1 = parse_request(WireProtocol::Anthropic, &req1, None);
        let p2 = parse_request(WireProtocol::Anthropic, &req2, None);
        let r1 = persist_sections(&store, &p1.sections);
        let r2 = persist_sections(&store, &p2.sections);

        let diff = analyze_turn_diff(
            &store,
            WireProtocol::Anthropic,
            "claude-sonnet-4-5",
            1024,
            300,
            false,
            Some(Utc::now() - Duration::seconds(10)),
            None,
            Some(&r1),
            &p2,
            &r2,
            &TokenUsage {
                uncached_input_tokens: 2500,
                ..Default::default()
            },
            false,
        );
        assert_eq!(diff.status, CacheStatus::MissDynamicToken);
        let d = diff.first_divergence.unwrap();
        assert_eq!(d.section, "system");
        assert_eq!(d.line_no, 3);
        assert_eq!(d.pattern_hint.as_deref(), Some("timestamp"));
    }

    #[test]
    fn detects_tool_order_drift_as_stabilizable() {
        let store = Store::new_ephemeral();
        let desc = "Tool doc ".repeat(300);
        let req1 = json!({
            "model": "claude-sonnet-4-5",
            "tools": [
                {"name": "alpha", "description": desc, "input_schema": {"type": "object", "properties": {"a": {}, "b": {}}}},
                {"name": "beta", "description": desc, "input_schema": {"type": "object"}}
            ],
            "messages": [{"role": "user", "content": "hi"}]
        });
        let req2 = json!({
            "model": "claude-sonnet-4-5",
            "tools": [
                {"name": "beta", "description": desc, "input_schema": {"type": "object"}},
                {"name": "alpha", "description": desc, "input_schema": {"type": "object", "properties": {"b": {}, "a": {}}}}
            ],
            "messages": [{"role": "user", "content": "hi"}, {"role": "user", "content": "next"}]
        });
        let p1 = parse_request(WireProtocol::Anthropic, &req1, None);
        let p2 = parse_request(WireProtocol::Anthropic, &req2, None);
        let r1 = persist_sections(&store, &p1.sections);
        let r2 = persist_sections(&store, &p2.sections);

        let diff = analyze_turn_diff(
            &store,
            WireProtocol::Anthropic,
            "claude-sonnet-4-5",
            1024,
            300,
            false,
            Some(Utc::now() - Duration::seconds(5)),
            None,
            Some(&r1),
            &p2,
            &r2,
            &TokenUsage {
                cache_write_5m_tokens: 2000,
                ..Default::default()
            },
            false,
        );
        assert_eq!(diff.status, CacheStatus::MissKeyOrToolOrder);
        assert!(diff.status.is_stabilizable());
    }

    #[test]
    fn distinguishes_partial_breakpoint_ttl_expiry_and_upstream_eviction() {
        let store = Store::new_ephemeral();
        let big_msg = "Conversation history detail. ".repeat(400);
        let req1 = json!({
            "model": "claude-sonnet-4-5",
            "system": [{"type": "text", "text": "Static sys".repeat(150), "cache_control": {"type": "ephemeral"}}],
            "messages": [{"role": "user", "content": big_msg}]
        });
        let req2 = json!({
            "model": "claude-sonnet-4-5",
            "system": [{"type": "text", "text": "Static sys".repeat(150), "cache_control": {"type": "ephemeral"}}],
            "messages": [
                {"role": "user", "content": big_msg},
                {"role": "assistant", "content": "ack"},
                {"role": "user", "content": "continue"}
            ]
        });
        let p1 = parse_request(WireProtocol::Anthropic, &req1, None);
        let p2 = parse_request(WireProtocol::Anthropic, &req2, None);
        let r1 = persist_sections(&store, &p1.sections);
        let r2 = persist_sections(&store, &p2.sections);

        // 1. Partial breakpoint: system 命中 400 tokens，但历史 3000 tokens 漏打滑动断点
        let partial = analyze_turn_diff(
            &store,
            WireProtocol::Anthropic,
            "claude-sonnet-4-5",
            1024,
            300,
            false,
            Some(Utc::now() - Duration::seconds(15)),
            None,
            Some(&r1),
            &p2,
            &r2,
            &TokenUsage {
                cache_read_tokens: 400,
                uncached_input_tokens: 3000,
                ..Default::default()
            },
            false,
        );
        assert_eq!(partial.status, CacheStatus::MissPartialBreakpoint);
        assert!(partial.status.is_avoidable_miss());

        // 2. TTL 过期（超过 300s，且已有完整断点）-> 非代码浪费
        let req_with_msg_bp = json!({
            "model": "claude-sonnet-4-5",
            "system": [{"type": "text", "text": "Static sys".repeat(150), "cache_control": {"type": "ephemeral"}}],
            "messages": [
                {"role": "user", "content": [{"type": "text", "text": big_msg, "cache_control": {"type": "ephemeral"}}]},
                {"role": "user", "content": "after 10 minutes"}
            ]
        });
        let p_bp = parse_request(WireProtocol::Anthropic, &req_with_msg_bp, None);
        let r_bp = persist_sections(&store, &p_bp.sections);
        let ttl = analyze_turn_diff(
            &store,
            WireProtocol::Anthropic,
            "claude-sonnet-4-5",
            1024,
            300,
            false,
            Some(Utc::now() - Duration::seconds(600)),
            None,
            Some(&r_bp),
            &p_bp,
            &r_bp,
            &TokenUsage {
                cache_write_5m_tokens: 3400,
                ..Default::default()
            },
            false,
        );
        assert_eq!(ttl.status, CacheStatus::MissTtlExpired);
        assert!(!ttl.status.is_avoidable_miss());

        // 3. TTL 内字节 100% 一致但上游返回 0 -> 上游分片/驱逐（不制造假红柱）
        let evicted = analyze_turn_diff(
            &store,
            WireProtocol::Anthropic,
            "claude-sonnet-4-5",
            1024,
            300,
            false,
            Some(Utc::now() - Duration::seconds(20)),
            None,
            Some(&r_bp),
            &p_bp,
            &r_bp,
            &TokenUsage {
                cache_write_5m_tokens: 3400,
                ..Default::default()
            },
            false,
        );
        assert_eq!(evicted.status, CacheStatus::MissUpstreamEvicted);
        assert!(!evicted.status.is_avoidable_miss());
    }
}
