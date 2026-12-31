//! Neji 核心领域数据类型定义。
//!
//! 统一供 `neji-core`、`neji-cli`、`src-tauri` 与前端 TypeScript 消费，
//! 确保跨进程控制面、SQLite 存储与前端示波器使用完全一致的数据结构。

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// 线协议类型（决定请求/响应 JSON 与 SSE 帧解析方式）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WireProtocol {
    Anthropic,
    OpenaiChat,
    OpenaiResponses,
}

impl WireProtocol {
    pub fn as_str(&self) -> &'static str {
        match self {
            WireProtocol::Anthropic => "anthropic",
            WireProtocol::OpenaiChat => "openai-chat",
            WireProtocol::OpenaiResponses => "openai-responses",
        }
    }
}

/// 缓存方言类型（解耦线协议与底层供应商缓存语义，避免向第三方中转注入非标字段）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum CacheDialect {
    #[default]
    Auto,
    Anthropic,
    Openai,
    Generic,
}

/// 熔断与护栏三态执行模型（开箱默认 Warn，保证首次接入零误杀）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum GuardMode {
    Off,
    #[default]
    Warn,
    Block,
}

/// 会话来源标记（用于区分日常开发流量与 CI 回归门禁，避免 CI 污染每日预算）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SessionSource {
    #[default]
    Interactive,
    CiRun,
}

impl SessionSource {
    pub fn as_str(&self) -> &'static str {
        match self {
            SessionSource::Interactive => "interactive",
            SessionSource::CiRun => "ci_run",
        }
    }
}

/// 缓存诊断主状态（严格区分代码/配置故障与冷启动/TTL/上游驱逐，杜绝假红柱）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CacheStatus {
    /// 首轮冷启动或总输入低于供应商缓存最低门槛（绝不记浪费）。
    ColdStart,
    /// 缓存命中率达到可缓存前缀的预期占比。
    Hit,
    /// Anthropic 前序稳定且超门槛，但完全未带 `cache_control` 断点（可无损自动修复）。
    MissMissingBreakpoint,
    /// Anthropic 已给 tools/system 打断点，但漏打多轮历史滑动断点（可无损自动修复）。
    MissPartialBreakpoint,
    /// 工具数组顺序或 JSON Schema 键名排序漂移，AST 语义等价（可无损自动修复）。
    MissKeyOrToolOrder,
    /// 首次分叉处命中时间戳、UUID、RequestID 等高频动态字段。
    MissDynamicToken,
    /// 工具定义被增删或描述/参数发生实质变更。
    MissToolSchemaDrift,
    /// 早期历史消息被修改、重排或中部截断（破坏 append-only）。
    MissHistoryMutated,
    /// 前缀字节完全一致但超 TTL 自然过期（橙色提示，不计代码浪费、不卡 CI）。
    MissTtlExpired,
    /// 前缀字节完全一致且未超 TTL，但上游分片路由或负载驱逐（橙色提示，不计浪费、不卡 CI）。
    MissUpstreamEvicted,
    /// 其他前缀实质文本变更。
    MissOther,
}

impl CacheStatus {
    /// 是否属于可避免的代码/配置类 Cache Miss（计入 wasted_miss_usd 与 CI --max-miss-rate）。
    pub fn is_avoidable_miss(&self) -> bool {
        matches!(
            self,
            CacheStatus::MissMissingBreakpoint
                | CacheStatus::MissPartialBreakpoint
                | CacheStatus::MissKeyOrToolOrder
                | CacheStatus::MissDynamicToken
                | CacheStatus::MissToolSchemaDrift
                | CacheStatus::MissHistoryMutated
                | CacheStatus::MissOther
        )
    }

    /// 是否可由无损稳缓存护栏直接消除（对应 CI --fail-on-stabilizable-miss）。
    pub fn is_stabilizable(&self) -> bool {
        matches!(
            self,
            CacheStatus::MissMissingBreakpoint
                | CacheStatus::MissPartialBreakpoint
                | CacheStatus::MissKeyOrToolOrder
        )
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            CacheStatus::ColdStart => "cold_start",
            CacheStatus::Hit => "hit",
            CacheStatus::MissMissingBreakpoint => "miss_missing_breakpoint",
            CacheStatus::MissPartialBreakpoint => "miss_partial_breakpoint",
            CacheStatus::MissKeyOrToolOrder => "miss_key_or_tool_order",
            CacheStatus::MissDynamicToken => "miss_dynamic_token",
            CacheStatus::MissToolSchemaDrift => "miss_tool_schema_drift",
            CacheStatus::MissHistoryMutated => "miss_history_mutated",
            CacheStatus::MissTtlExpired => "miss_ttl_expired",
            CacheStatus::MissUpstreamEvicted => "miss_upstream_evicted",
            CacheStatus::MissOther => "miss_other",
        }
    }
}

/// 标准化 Token 用量（统一兼容 Anthropic 加法口径与 OpenAI 包含口径）。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TokenUsage {
    /// 非缓存普通输入 token（Anthropic 原生 input_tokens；OpenAI 为 prompt_tokens - cached_tokens）。
    pub uncached_input_tokens: u64,
    /// 5 分钟 TTL 缓存写入 token（Anthropic 1.25x；无分项时默认归此项）。
    pub cache_write_5m_tokens: u64,
    /// 1 小时 TTL 缓存写入 token（Anthropic 2.0x）。
    pub cache_write_1h_tokens: u64,
    /// 缓存读取命中 token（Anthropic 0.1x；OpenAI cached_tokens）。
    pub cache_read_tokens: u64,
    /// 模型输出 token。
    pub output_tokens: u64,
}

impl TokenUsage {
    /// 总输入 token（含未缓存输入 + 缓存写 + 缓存读）。
    pub fn total_input_tokens(&self) -> u64 {
        self.uncached_input_tokens
            + self.cache_write_5m_tokens
            + self.cache_write_1h_tokens
            + self.cache_read_tokens
    }

    /// 总缓存写 token。
    pub fn total_cache_write_tokens(&self) -> u64 {
        self.cache_write_5m_tokens + self.cache_write_1h_tokens
    }

    /// 实际缓存命中率（0.0..=1.0）。
    pub fn cache_hit_ratio(&self) -> f64 {
        let total = self.total_input_tokens();
        if total == 0 {
            0.0
        } else {
            self.cache_read_tokens as f64 / total as f64
        }
    }
}

/// 四口径费用明细 + Dry-Run 独立模拟省钱（全部 Option<f64> 以支持 Unpriced 优雅降级）。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CostBreakdown {
    pub unpriced: bool,
    pub actual_cost_usd: Option<f64>,
    pub saved_by_cache_usd: Option<f64>,
    pub wasted_miss_usd: Option<f64>,
    /// 开启无损护栏后，因入站 raw 原本会 Miss 但 sent 实际命中而兜住省下的金额。
    pub prevented_waste_usd: Option<f64>,
    /// 自动断点 Dry-Run 预估本轮可额外省下的金额（不混入实际账本）。
    pub simulated_savings_usd: Option<f64>,
}

/// 逻辑区块内容寻址引用（tools / system / instructions / message / response）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SectionRef {
    pub section: String,
    pub index: usize,
    pub label: String,
    pub blob_hash: String,
    pub byte_len: usize,
    pub est_tokens: u64,
    pub has_cache_control: bool,
    pub cache_ttl: Option<String>,
}

/// 首次字节/行级分叉定位详情。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FirstDivergence {
    pub section: String,
    pub item_index: usize,
    pub json_path: String,
    pub line_no: usize,
    pub before_excerpt: String,
    pub after_excerpt: String,
    /// 该分叉点之后被连带击穿的后缀预估 token 规模。
    pub invalidated_suffix_tokens: u64,
    /// 命中的具体模式（例如 timestamp / uuid / tool_order / schema_key_order / tool_name）。
    pub pattern_hint: Option<String>,
}

/// 响应侧重组出的工具调用条目（用于 MCP 命中统计、死循环指纹与主窗复盘）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCallRecord {
    pub call_id: Option<String>,
    pub name: String,
    pub arguments_json: String,
    /// 工具名 + 规范化入参的 SHA-256 指纹（用于重复死循环侦测）。
    pub fingerprint: String,
}

/// 响应侧精简结构化摘要（3A 拍板：压缩留存回复文本与完整工具调用，受纯内存模式与 14 天清理管控）。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ResponseSummary {
    pub response_id: Option<String>,
    pub stop_reason: Option<String>,
    pub text_blob_hash: Option<String>,
    pub tool_calls: Vec<ToolCallRecord>,
}

/// 单轮工具定义快照（用于 MCP Schema 膨胀体检）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolSchemaSnapshot {
    pub name: String,
    pub server_group: String,
    pub byte_len: usize,
    pub est_tokens: u64,
}

/// 护栏介入留痕记录。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GuardrailAction {
    pub stabilized_tools_order: bool,
    pub stabilized_schema_keys: bool,
    pub injected_breakpoints: usize,
    pub dry_run_breakpoints: usize,
    pub injected_stream_usage: bool,
    pub fallback_retried_raw: bool,
    pub warnings: Vec<String>,
    pub tripped_rule: Option<String>,
    pub blocked: bool,
}

/// 单轮请求完整落库记录。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TurnRecord {
    pub id: String,
    pub session_id: String,
    pub parent_turn_id: Option<String>,
    pub turn_index: u32,
    pub created_at: DateTime<Utc>,
    pub latency_ms: u64,
    pub first_byte_ms: Option<u64>,
    pub protocol: WireProtocol,
    pub profile: String,
    pub model: String,
    pub stream: bool,
    pub status_code: u16,
    pub usage: TokenUsage,
    pub cost: CostBreakdown,
    pub cache_status: CacheStatus,
    pub raw_cache_status: CacheStatus,
    pub expected_cacheable_prefix_tokens: u64,
    pub first_divergence: Option<FirstDivergence>,
    pub raw_first_divergence: Option<FirstDivergence>,
    pub raw_refs: Vec<SectionRef>,
    pub sent_refs: Vec<SectionRef>,
    pub response_summary: ResponseSummary,
    pub tools: Vec<ToolSchemaSnapshot>,
    pub guardrail: GuardrailAction,
    pub fix_prompt: Option<String>,
    pub notes: Vec<String>,
}

/// 会话列表摘要。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionSummary {
    pub id: String,
    pub source: SessionSource,
    pub protocol: WireProtocol,
    pub profile: String,
    pub model: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub turn_count: u32,
    pub total_input_tokens: u64,
    pub total_cache_read_tokens: u64,
    pub total_output_tokens: u64,
    pub total_actual_cost_usd: Option<f64>,
    pub total_saved_usd: Option<f64>,
    pub total_wasted_usd: Option<f64>,
    pub total_prevented_usd: Option<f64>,
    pub avoidable_miss_count: u32,
    pub has_unpriced: bool,
    pub has_warning: bool,
    pub has_tripped: bool,
    pub last_status: CacheStatus,
    pub title: String,
}

/// 单个工具的跨会话膨胀与命中审计。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolAuditItem {
    pub name: String,
    pub server_group: String,
    pub avg_schema_tokens: u64,
    pub turns_injected: u64,
    pub total_injected_tokens: u64,
    pub estimated_schema_cost_usd: Option<f64>,
    pub times_invoked: u64,
    pub is_zombie: bool,
}

/// 按 MCP Server 分组的膨胀体检结果。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpServerAudit {
    pub server_group: String,
    pub tool_count: usize,
    pub zombie_tool_count: usize,
    pub avg_schema_tokens_per_turn: u64,
    pub total_injected_tokens: u64,
    pub estimated_schema_cost_usd: Option<f64>,
    pub total_invocations: u64,
    pub tools: Vec<ToolAuditItem>,
}

/// 今日实时全局统计摘要（供菜单栏 Tray、Popover 与 `neji status` 共用）。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TodaySummary {
    pub turn_count: u64,
    pub session_count: u64,
    pub actual_cost_usd: f64,
    pub saved_by_cache_usd: f64,
    pub wasted_miss_usd: f64,
    pub prevented_waste_usd: f64,
    pub simulated_savings_usd: f64,
    pub cache_hit_ratio: f64,
    pub avoidable_miss_count: u64,
    pub unpriced_turn_count: u64,
    pub active_alerts: u64,
    pub health: TrayHealth,
}

/// 顶部菜单栏健康指示状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TrayHealth {
    #[default]
    Idle,
    Healthy,
    Warning,
    Miss,
    Tripped,
}

/// 实时事件总线载荷（供 Tauri Events 与控制面 SSE 共用）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RealtimeEvent {
    TurnRecorded {
        turn: Box<TurnRecord>,
        today: TodaySummary,
    },
    GuardrailAlert {
        session_id: String,
        rule_id: String,
        blocked: bool,
        message: String,
        today: TodaySummary,
    },
    ConfigUpdated,
    DataCleared,
}

/// 控制面状态响应（兼容 Ephemeral 纯内存模式查询）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuntimeStatus {
    pub pid: u32,
    pub version: String,
    pub proxy_addr: String,
    pub control_addr: String,
    pub ephemeral: bool,
    pub db_path: Option<String>,
    pub started_at: DateTime<Utc>,
    pub today: TodaySummary,
    pub stabilize_tools_order: bool,
    pub stabilize_schema_keys: bool,
    pub auto_breakpoints: bool,
    pub auto_breakpoints_dry_run: bool,
    pub guard_mode: GuardMode,
    pub session_cap_usd: Option<f64>,
    pub daily_cap_usd: Option<f64>,
    pub session_overrides: BTreeMap<String, SessionOverride>,
}

/// 会话级临时放行记录（内存态，支持 +1 轮单次放行或临时提额 +$5）。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SessionOverride {
    pub allow_once_remaining: u32,
    pub extra_budget_usd: f64,
    pub ignore_loop_until_turn: u32,
}
