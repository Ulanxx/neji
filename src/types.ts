/** 与 crates/neji-core/src/types.rs 严格对齐的前端类型契约。 */

export type WireProtocol = "anthropic" | "openai-chat" | "openai-responses";
export type CacheDialect = "auto" | "anthropic" | "openai" | "generic";
export type GuardMode = "off" | "warn" | "block";
export type SessionSource = "interactive" | "ci_run";
export type TrayHealth = "idle" | "healthy" | "warning" | "miss" | "tripped";

export type CacheStatus =
  | "cold_start"
  | "hit"
  | "miss_missing_breakpoint"
  | "miss_partial_breakpoint"
  | "miss_key_or_tool_order"
  | "miss_dynamic_token"
  | "miss_tool_schema_drift"
  | "miss_history_mutated"
  | "miss_ttl_expired"
  | "miss_upstream_evicted"
  | "miss_other";

export interface TokenUsage {
  uncached_input_tokens: number;
  cache_write_5m_tokens: number;
  cache_write_1h_tokens: number;
  cache_read_tokens: number;
  output_tokens: number;
}

export interface CostBreakdown {
  unpriced: boolean;
  actual_cost_usd: number | null;
  saved_by_cache_usd: number | null;
  wasted_miss_usd: number | null;
  prevented_waste_usd: number | null;
  simulated_savings_usd: number | null;
}

export interface SectionRef {
  section: string;
  index: number;
  label: string;
  blob_hash: string;
  byte_len: number;
  est_tokens: number;
  has_cache_control: boolean;
  cache_ttl: string | null;
}

export interface FirstDivergence {
  section: string;
  item_index: number;
  json_path: string;
  line_no: number;
  before_excerpt: string;
  after_excerpt: string;
  invalidated_suffix_tokens: number;
  pattern_hint: string | null;
}

export interface ToolCallRecord {
  call_id: string | null;
  name: string;
  arguments_json: string;
  fingerprint: string;
}

export interface ResponseSummary {
  response_id: string | null;
  stop_reason: string | null;
  text_blob_hash: string | null;
  tool_calls: ToolCallRecord[];
}

export interface ToolSchemaSnapshot {
  name: string;
  server_group: string;
  byte_len: number;
  est_tokens: number;
}

export interface GuardrailAction {
  stabilized_tools_order: boolean;
  stabilized_schema_keys: boolean;
  injected_breakpoints: number;
  dry_run_breakpoints: number;
  injected_stream_usage: boolean;
  fallback_retried_raw: boolean;
  warnings: string[];
  tripped_rule: string | null;
  blocked: boolean;
}

export interface TurnRecord {
  id: string;
  session_id: string;
  parent_turn_id: string | null;
  turn_index: number;
  created_at: string;
  latency_ms: number;
  first_byte_ms: number | null;
  protocol: WireProtocol;
  profile: string;
  model: string;
  stream: boolean;
  status_code: number;
  usage: TokenUsage;
  cost: CostBreakdown;
  cache_status: CacheStatus;
  raw_cache_status: CacheStatus;
  expected_cacheable_prefix_tokens: number;
  first_divergence: FirstDivergence | null;
  raw_first_divergence: FirstDivergence | null;
  raw_refs: SectionRef[];
  sent_refs: SectionRef[];
  response_summary: ResponseSummary;
  tools: ToolSchemaSnapshot[];
  guardrail: GuardrailAction;
  fix_prompt: string | null;
  notes: string[];
}

export interface SessionSummary {
  id: string;
  source: SessionSource;
  protocol: WireProtocol;
  profile: string;
  model: string;
  created_at: string;
  updated_at: string;
  turn_count: number;
  total_input_tokens: number;
  total_cache_read_tokens: number;
  total_output_tokens: number;
  total_actual_cost_usd: number | null;
  total_saved_usd: number | null;
  total_wasted_usd: number | null;
  total_prevented_usd: number | null;
  avoidable_miss_count: number;
  has_unpriced: boolean;
  has_warning: boolean;
  has_tripped: boolean;
  last_status: CacheStatus;
  title: string;
}

export interface ToolAuditItem {
  name: string;
  server_group: string;
  avg_schema_tokens: number;
  turns_injected: number;
  total_injected_tokens: number;
  estimated_schema_cost_usd: number | null;
  times_invoked: number;
  is_zombie: boolean;
}

export interface McpServerAudit {
  server_group: string;
  tool_count: number;
  zombie_tool_count: number;
  avg_schema_tokens_per_turn: number;
  total_injected_tokens: number;
  estimated_schema_cost_usd: number | null;
  total_invocations: number;
  tools: ToolAuditItem[];
}

export interface TodaySummary {
  turn_count: number;
  session_count: number;
  actual_cost_usd: number;
  saved_by_cache_usd: number;
  wasted_miss_usd: number;
  prevented_waste_usd: number;
  simulated_savings_usd: number;
  cache_hit_ratio: number;
  avoidable_miss_count: number;
  unpriced_turn_count: number;
  active_alerts: number;
  health: TrayHealth;
}

export interface SessionOverride {
  allow_once_remaining: number;
  extra_budget_usd: number;
  ignore_loop_until_turn: number;
}

export interface RuntimeStatus {
  pid: number;
  version: string;
  proxy_addr: string;
  control_addr: string;
  ephemeral: boolean;
  db_path: string | null;
  started_at: string;
  today: TodaySummary;
  stabilize_tools_order: boolean;
  stabilize_schema_keys: boolean;
  auto_breakpoints: boolean;
  auto_breakpoints_dry_run: boolean;
  guard_mode: GuardMode;
  session_cap_usd: number | null;
  daily_cap_usd: number | null;
  session_overrides: Record<string, SessionOverride>;
}

export interface UpstreamProfile {
  upstream_base_url: string;
  wire_protocol: WireProtocol;
  cache_dialect: CacheDialect;
}

export interface GuardrailConfig {
  stabilize_tools_order: boolean;
  stabilize_schema_keys: boolean;
  auto_breakpoints: boolean;
  auto_breakpoints_dry_run: boolean;
  inject_openai_stream_usage: boolean;
  guard_mode: GuardMode;
  session_cap_mode: GuardMode | null;
  session_cap_usd: number | null;
  daily_cap_mode: GuardMode | null;
  daily_cap_usd: number | null;
  loop_guard_mode: GuardMode | null;
  loop_threshold: number;
  continuous_bleed_threshold: number;
}

export interface NejiConfig {
  listen_port: number;
  default_anthropic_upstream: string;
  default_openai_upstream: string;
  profiles: Record<string, UpstreamProfile>;
  guardrails: GuardrailConfig;
  retention_days: number;
  max_db_mb: number;
  ephemeral_mode: boolean;
  mcp_config_paths: string[];
  locale: string;
  tray_metric: "today_cost" | "hit_rate";
}

export interface ModelPrice {
  model_pattern: string;
  input_per_mtok: number;
  output_per_mtok: number;
  cache_read_per_mtok: number;
  cache_write_5m_per_mtok: number;
  cache_write_1h_per_mtok: number;
  min_cacheable_tokens: number;
  default_ttl_secs: number;
}

export type RealtimeEvent =
  | { type: "turn_recorded"; turn: TurnRecord; today: TodaySummary }
  | {
      type: "guardrail_alert";
      session_id: string;
      rule_id: string;
      blocked: boolean;
      message: string;
      today: TodaySummary;
    }
  | { type: "config_updated" }
  | { type: "data_cleared" };

export function isAvoidableMiss(status: CacheStatus): boolean {
  return (
    status === "miss_missing_breakpoint" ||
    status === "miss_partial_breakpoint" ||
    status === "miss_key_or_tool_order" ||
    status === "miss_dynamic_token" ||
    status === "miss_tool_schema_drift" ||
    status === "miss_history_mutated" ||
    status === "miss_other"
  );
}

export function isStabilizable(status: CacheStatus): boolean {
  return (
    status === "miss_missing_breakpoint" ||
    status === "miss_partial_breakpoint" ||
    status === "miss_key_or_tool_order"
  );
}

export function totalInputTokens(u: TokenUsage): number {
  return (
    u.uncached_input_tokens +
    u.cache_write_5m_tokens +
    u.cache_write_1h_tokens +
    u.cache_read_tokens
  );
}

export function formatUsd(v: number | null | undefined, digits = 4): string {
  if (v === null || v === undefined || Number.isNaN(v)) return "Unpriced";
  if (v === 0) return "$0.00";
  if (v >= 1) return `$${v.toFixed(2)}`;
  return `$${v.toFixed(digits)}`;
}

export function formatTokens(n: number): string {
  if (n >= 1_000_000) return `${(n / 1_000_000).toFixed(2)}M`;
  if (n >= 1_000) return `${(n / 1_000).toFixed(1)}k`;
  return String(n);
}
