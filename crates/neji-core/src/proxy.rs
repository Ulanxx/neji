//! Neji 核心引擎状态与透明 HTTP/SSE 零缓冲反向代理。

use crate::config::{GuardrailConfig, NejiConfig, UpstreamProfile};
use crate::diff::{analyze_turn_diff, persist_sections};
use crate::event_bus::EventBus;
use crate::guardrail::{apply_lossless_rewrites, build_tripped_429_body, evaluate_pre_flight};
use crate::mcp_audit::{classify_tools, parse_mcp_server_names_from_paths};
use crate::pricing::{ModelPrice, PricingCatalog};
use crate::protocol::{parse_non_stream_response, parse_request, SseAccumulator};
use crate::session::{ephemeral_auth_fingerprint, SessionTracker};
use crate::storage::Store;
use crate::types::{
    CacheDialect, CacheStatus, GuardrailAction, RealtimeEvent, ResponseSummary, RuntimeStatus,
    SessionOverride, SessionSource, TodaySummary, TokenUsage, TurnRecord, WireProtocol,
};
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Router;
use bytes::Bytes;
use chrono::{DateTime, Utc};
use futures_util::StreamExt;
use parking_lot::RwLock;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use uuid::Uuid;

/// 代理运行核心引擎（无 GUI 依赖，可内嵌至 `neji-cli` 与 `src-tauri`）。
pub struct NejiEngine {
    pub config: RwLock<NejiConfig>,
    pub config_path: Option<PathBuf>,
    pub store: Arc<Store>,
    pub pricing: RwLock<PricingCatalog>,
    pub sessions: SessionTracker,
    pub event_bus: EventBus,
    pub http_client: reqwest::Client,
    pub source: SessionSource,
    pub started_at: DateTime<Utc>,
    pub proxy_addr: RwLock<String>,
    pub control_addr: RwLock<String>,
    pub session_overrides: RwLock<BTreeMap<String, SessionOverride>>,
    /// 记住不兼容 `stream_options.include_usage` 的第三方 Profile，避免重复触发 400 回退。
    pub no_stream_usage_profiles: RwLock<BTreeSet<String>>,
    /// 从 `.mcp.json` 被动解析出的 MCP Server 名称集合缓存。
    pub known_mcp_servers: RwLock<BTreeSet<String>>,
}

impl NejiEngine {
    pub fn new(
        config: NejiConfig,
        config_path: Option<PathBuf>,
        store: Arc<Store>,
        source: SessionSource,
    ) -> Arc<Self> {
        let overrides = store.list_custom_prices().unwrap_or_default();
        let known_servers = parse_mcp_server_names_from_paths(&config.mcp_config_paths);
        let http_client = reqwest::Client::builder()
            .pool_max_idle_per_host(16)
            .tcp_nodelay(true)
            .build()
            .expect("构建上游 HTTP 客户端失败");

        Arc::new(Self {
            config: RwLock::new(config),
            config_path,
            store,
            pricing: RwLock::new(PricingCatalog::new(overrides)),
            sessions: SessionTracker::default(),
            event_bus: EventBus::default(),
            http_client,
            source,
            started_at: Utc::now(),
            proxy_addr: RwLock::new(String::new()),
            control_addr: RwLock::new(String::new()),
            session_overrides: RwLock::new(BTreeMap::new()),
            no_stream_usage_profiles: RwLock::new(BTreeSet::new()),
            known_mcp_servers: RwLock::new(known_servers),
        })
    }

    /// 构造 axum 代理 Router（承接所有入站 LLM 协议路径）。
    pub fn proxy_router(self: &Arc<Self>) -> Router {
        Router::new()
            .fallback(handle_proxy_request)
            .with_state(Arc::clone(self))
    }

    /// 更新并可选持久化配置（同步刷新被动 `.mcp.json` 解析缓存）。
    pub fn update_config(&self, new_cfg: NejiConfig) -> Result<(), String> {
        let servers = parse_mcp_server_names_from_paths(&new_cfg.mcp_config_paths);
        *self.known_mcp_servers.write() = servers;
        if let Some(path) = &self.config_path {
            new_cfg.save(path).map_err(|e| e.to_string())?;
        }
        *self.config.write() = new_cfg;
        self.event_bus.publish(RealtimeEvent::ConfigUpdated);
        Ok(())
    }

    /// 快速更新护栏开关与三态配置。
    pub fn update_guardrails(&self, guardrails: GuardrailConfig) -> Result<(), String> {
        let mut cfg = self.config.read().clone();
        cfg.guardrails = guardrails;
        self.update_config(cfg)
    }

    /// 补录或覆盖模型自定义单价（同时落库与即时生效）。
    pub fn set_custom_price(&self, model: String, price: ModelPrice) -> Result<(), String> {
        self.store
            .set_custom_price(&model, &price)
            .map_err(|e| e.to_string())?;
        self.pricing.write().set_override(model, price);
        self.event_bus.publish(RealtimeEvent::ConfigUpdated);
        Ok(())
    }

    /// 写入手动工具 → MCP Server 归组映射。
    pub fn set_mcp_mapping(&self, tool_name: &str, server_group: &str) -> Result<(), String> {
        self.store
            .set_mcp_mapping(tool_name, server_group)
            .map_err(|e| e.to_string())?;
        self.event_bus.publish(RealtimeEvent::ConfigUpdated);
        Ok(())
    }

    /// 会话临时放行：单次放行 +1 轮，或临时提高本会话上限 +$5，或放行后续死循环。
    pub fn apply_session_override(
        &self,
        session_id: &str,
        allow_once: u32,
        add_budget_usd: f64,
        ignore_loop_turns: u32,
    ) {
        let current_turns = self
            .store
            .get_session_turns(session_id)
            .map(|t| t.len() as u32)
            .unwrap_or(0);
        let mut map = self.session_overrides.write();
        let entry = map.entry(session_id.to_string()).or_default();
        entry.allow_once_remaining += allow_once;
        entry.extra_budget_usd += add_budget_usd;
        if ignore_loop_turns > 0 {
            entry.ignore_loop_until_turn = current_turns + ignore_loop_turns;
        }
        drop(map);
        self.event_bus.publish(RealtimeEvent::ConfigUpdated);
    }

    /// 清空全部遥测数据并重置内存会话索引。
    pub fn clear_telemetry(&self) -> Result<(), String> {
        self.store.clear_telemetry().map_err(|e| e.to_string())?;
        self.sessions.clear();
        self.session_overrides.write().clear();
        self.event_bus.publish(RealtimeEvent::DataCleared);
        Ok(())
    }

    /// 获取当前运行时完整状态快照（兼容纯内存 Ephemeral 模式）。
    pub fn runtime_status(&self) -> RuntimeStatus {
        let cfg = self.config.read().clone();
        let today = self.store.today_summary().unwrap_or_default();
        RuntimeStatus {
            pid: std::process::id(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            proxy_addr: self.proxy_addr.read().clone(),
            control_addr: self.control_addr.read().clone(),
            ephemeral: self.store.is_ephemeral(),
            db_path: self
                .store
                .db_path()
                .map(|p| p.to_string_lossy().to_string()),
            started_at: self.started_at,
            today,
            stabilize_tools_order: cfg.guardrails.stabilize_tools_order,
            stabilize_schema_keys: cfg.guardrails.stabilize_schema_keys,
            auto_breakpoints: cfg.guardrails.auto_breakpoints,
            auto_breakpoints_dry_run: cfg.guardrails.auto_breakpoints_dry_run,
            guard_mode: cfg.guardrails.guard_mode,
            session_cap_usd: cfg.guardrails.session_cap_usd,
            daily_cap_usd: cfg.guardrails.daily_cap_usd,
            session_overrides: self.session_overrides.read().clone(),
        }
    }
}

/// 路由解析结果。
struct ResolvedRoute {
    profile_name: String,
    upstream_url: String,
    inspect_protocol: Option<WireProtocol>,
    cache_dialect: CacheDialect,
}

fn resolve_route(
    method: &Method,
    path_and_query: &str,
    cfg: &NejiConfig,
) -> Result<ResolvedRoute, (StatusCode, String)> {
    let (path, query) = match path_and_query.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (path_and_query, None),
    };

    // 1. 命名上游 Profile：/u/<profile>/...
    if let Some(rest) = path.strip_prefix("/u/") {
        let (profile_name, sub_path) = match rest.split_once('/') {
            Some((name, tail)) => (name, format!("/{tail}")),
            None => (rest, "/".to_string()),
        };
        let Some(profile): Option<&UpstreamProfile> = cfg.profiles.get(profile_name) else {
            return Err((
                StatusCode::NOT_FOUND,
                format!("Unknown Neji upstream profile `{profile_name}`"),
            ));
        };
        let inspect = if *method == Method::POST {
            detect_inference_protocol_from_path(&sub_path, Some(profile.wire_protocol))
        } else {
            None
        };
        let url = join_upstream(&profile.upstream_base_url, &sub_path, query);
        return Ok(ResolvedRoute {
            profile_name: profile_name.to_string(),
            upstream_url: url,
            inspect_protocol: inspect,
            cache_dialect: profile.cache_dialect,
        });
    }

    // 2. 零配置默认路由识别
    if path == "/v1/messages" || path == "/messages" {
        let url = join_upstream(&cfg.default_anthropic_upstream, "/v1/messages", query);
        return Ok(ResolvedRoute {
            profile_name: "default".to_string(),
            upstream_url: url,
            inspect_protocol: (*method == Method::POST).then_some(WireProtocol::Anthropic),
            cache_dialect: CacheDialect::Anthropic,
        });
    }
    if path.starts_with("/v1/messages/") {
        let url = join_upstream(&cfg.default_anthropic_upstream, path, query);
        return Ok(ResolvedRoute {
            profile_name: "default".to_string(),
            upstream_url: url,
            inspect_protocol: None,
            cache_dialect: CacheDialect::Anthropic,
        });
    }
    if path == "/v1/chat/completions" || path == "/chat/completions" {
        let url = join_upstream(&cfg.default_openai_upstream, "/v1/chat/completions", query);
        return Ok(ResolvedRoute {
            profile_name: "default".to_string(),
            upstream_url: url,
            inspect_protocol: (*method == Method::POST).then_some(WireProtocol::OpenaiChat),
            cache_dialect: CacheDialect::Openai,
        });
    }
    if path == "/v1/responses" || path == "/responses" {
        let url = join_upstream(&cfg.default_openai_upstream, "/v1/responses", query);
        return Ok(ResolvedRoute {
            profile_name: "default".to_string(),
            upstream_url: url,
            inspect_protocol: (*method == Method::POST).then_some(WireProtocol::OpenaiResponses),
            cache_dialect: CacheDialect::Openai,
        });
    }

    // 3. 其余辅助端点（如 /v1/models, /v1/embeddings）：按路径特征透明透传
    let base = if path.contains("anthropic") {
        &cfg.default_anthropic_upstream
    } else {
        &cfg.default_openai_upstream
    };
    let url = join_upstream(base, path, query);
    Ok(ResolvedRoute {
        profile_name: "default".to_string(),
        upstream_url: url,
        inspect_protocol: None,
        cache_dialect: CacheDialect::Auto,
    })
}

fn detect_inference_protocol_from_path(
    path: &str,
    profile_hint: Option<WireProtocol>,
) -> Option<WireProtocol> {
    if path.ends_with("/messages") {
        Some(WireProtocol::Anthropic)
    } else if path.ends_with("/chat/completions") {
        Some(WireProtocol::OpenaiChat)
    } else if path.ends_with("/responses") {
        Some(WireProtocol::OpenaiResponses)
    } else {
        let _ = profile_hint;
        None
    }
}

fn join_upstream(base: &str, path: &str, query: Option<&str>) -> String {
    let base_trimmed = base.trim_end_matches('/');
    // 避免 base 以 /v1 结尾而 path 也以 /v1 开头产生 /v1/v1
    let normalized_path = if base_trimmed.ends_with("/v1") && path.starts_with("/v1/") {
        &path[3..]
    } else {
        path
    };
    let mut full = format!("{base_trimmed}{normalized_path}");
    if let Some(q) = query {
        full.push('?');
        full.push_str(q);
    }
    full
}

/// 代理入口处理函数。
async fn handle_proxy_request(State(engine): State<Arc<NejiEngine>>, req: Request) -> Response {
    let start = Instant::now();
    let method = req.method().clone();
    let uri = req.uri().clone();
    let path_and_query = uri
        .path_and_query()
        .map(|pq| pq.as_str())
        .unwrap_or(uri.path())
        .to_string();
    let headers = req.headers().clone();

    let cfg = engine.config.read().clone();
    let route = match resolve_route(&method, &path_and_query, &cfg) {
        Ok(r) => r,
        Err((status, msg)) => {
            return (status, axum::Json(serde_json::json!({ "error": msg }))).into_response();
        }
    };

    let body_bytes = match axum::body::to_bytes(req.into_body(), 64 * 1024 * 1024).await {
        Ok(b) => b,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                axum::Json(serde_json::json!({ "error": format!("Failed to read body: {e}") })),
            )
                .into_response();
        }
    };

    // 非核心推理端点：直接原样透明透传
    let Some(protocol) = route.inspect_protocol else {
        return passthrough_raw(&engine, method, &route.upstream_url, &headers, body_bytes).await;
    };

    let Ok(raw_json) = serde_json::from_slice::<Value>(&body_bytes) else {
        return passthrough_raw(&engine, method, &route.upstream_url, &headers, body_bytes).await;
    };

    // 仅抽取不可逆内存态 Auth 摘要，绝不留存任何 API Key
    let auth_header_val = headers
        .get("x-api-key")
        .or_else(|| headers.get("authorization"))
        .and_then(|v| v.to_str().ok());
    let auth_fp = ephemeral_auth_fingerprint(auth_header_val);
    let explicit_session = headers
        .get("x-neji-session")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    // 1. 解析入站 raw 请求并落库去重块引用
    let raw_parsed = parse_request(protocol, &raw_json, explicit_session.clone());
    let raw_refs = persist_sections(&engine.store, &raw_parsed.sections);

    // 2. 会话归簇（先用 raw 归簇以供熔断预检）
    let sess_match = engine.sessions.resolve(
        &raw_parsed,
        &route.profile_name,
        &raw_refs,
        auth_fp.as_deref(),
    );
    let session_turns = engine
        .store
        .get_session_turns(&sess_match.session_id)
        .unwrap_or_default();
    let parent_turn = sess_match
        .parent_turn_id
        .as_deref()
        .and_then(|pid| session_turns.iter().find(|t| t.id == pid))
        .cloned();

    // 3. 三态熔断器预检（预算 + 重复工具死循环 + 持续失血告警）
    let is_priced = engine.pricing.read().lookup(&raw_parsed.model).is_some();
    let session_spent = engine
        .store
        .session_spent_usd(&sess_match.session_id)
        .unwrap_or(0.0);
    let daily_spent = engine
        .store
        .today_summary()
        .map(|s| s.actual_cost_usd)
        .unwrap_or(0.0);
    let current_override = engine
        .session_overrides
        .read()
        .get(&sess_match.session_id)
        .cloned();

    let pre_flight = evaluate_pre_flight(
        &cfg.guardrails,
        &session_turns,
        session_spent,
        daily_spent,
        is_priced,
        current_override.as_ref(),
    );

    if pre_flight.consumed_allow_once {
        if let Some(ov) = engine
            .session_overrides
            .write()
            .get_mut(&sess_match.session_id)
        {
            ov.allow_once_remaining = ov.allow_once_remaining.saturating_sub(1);
        }
    }

    if pre_flight.blocked {
        let rule_id = pre_flight
            .tripped_rule
            .clone()
            .unwrap_or_else(|| "guardrail_tripped".to_string());
        let msg = pre_flight
            .message
            .clone()
            .unwrap_or_else(|| "Request blocked by Neji circuit breaker".to_string());

        let turn_id = format!("turn_{}", &Uuid::new_v4().simple().to_string()[..12]);
        let manual_map = engine.store.list_mcp_mappings().unwrap_or_default();
        let known_mcp = engine.known_mcp_servers.read().clone();
        let tools_snap = classify_tools(&raw_parsed.tools, &known_mcp, &manual_map);

        let blocked_turn = TurnRecord {
            id: turn_id,
            session_id: sess_match.session_id.clone(),
            parent_turn_id: sess_match.parent_turn_id.clone(),
            turn_index: sess_match.turn_index,
            created_at: Utc::now(),
            latency_ms: start.elapsed().as_millis() as u64,
            first_byte_ms: Some(start.elapsed().as_millis() as u64),
            protocol,
            profile: route.profile_name.clone(),
            model: raw_parsed.model.clone(),
            stream: raw_parsed.stream,
            status_code: 429,
            usage: TokenUsage::default(),
            cost: Default::default(),
            cache_status: CacheStatus::ColdStart,
            raw_cache_status: CacheStatus::ColdStart,
            expected_cacheable_prefix_tokens: 0,
            first_divergence: None,
            raw_first_divergence: None,
            raw_refs: raw_refs.clone(),
            sent_refs: raw_refs,
            response_summary: ResponseSummary::default(),
            tools: tools_snap,
            guardrail: GuardrailAction {
                warnings: pre_flight.warnings,
                tripped_rule: Some(rule_id.clone()),
                blocked: true,
                ..Default::default()
            },
            fix_prompt: None,
            notes: vec![msg.clone()],
        };
        let _ =
            engine
                .store
                .record_turn(&blocked_turn, engine.source, &raw_parsed.first_user_preview);
        let today = engine.store.today_summary().unwrap_or_default();
        engine.event_bus.publish(RealtimeEvent::GuardrailAlert {
            session_id: sess_match.session_id,
            rule_id: rule_id.clone(),
            blocked: true,
            message: msg.clone(),
            today: today.clone(),
        });
        engine.event_bus.publish(RealtimeEvent::TurnRecorded {
            turn: Box::new(blocked_turn),
            today,
        });

        let err_body = build_tripped_429_body(protocol, &rule_id, &msg);
        let mut resp = (StatusCode::TOO_MANY_REQUESTS, axum::Json(err_body)).into_response();
        if let Ok(hv) = HeaderValue::from_str(&rule_id) {
            resp.headers_mut()
                .insert(HeaderName::from_static("x-neji-tripped"), hv);
        }
        return resp;
    }

    // 4. 执行 100% 无损稳缓存与断点管线
    let mut effective_guard_cfg = cfg.guardrails.clone();
    if engine
        .no_stream_usage_profiles
        .read()
        .contains(&route.profile_name)
    {
        effective_guard_cfg.inject_openai_stream_usage = false;
    }
    let min_cacheable = engine
        .pricing
        .read()
        .min_cacheable_tokens(&raw_parsed.model, protocol);
    let mut rewrite = apply_lossless_rewrites(
        &raw_json,
        protocol,
        route.cache_dialect,
        &effective_guard_cfg,
        min_cacheable,
    );
    rewrite.action.warnings.extend(pre_flight.warnings);
    if !rewrite.action.warnings.is_empty() {
        let today = engine.store.today_summary().unwrap_or_default();
        engine.event_bus.publish(RealtimeEvent::GuardrailAlert {
            session_id: sess_match.session_id.clone(),
            rule_id: "warning".to_string(),
            blocked: false,
            message: rewrite.action.warnings.join(" | "),
            today,
        });
    }

    let outbound_bytes = if rewrite.modified {
        Bytes::from(serde_json::to_vec(&rewrite.body).unwrap_or_else(|_| body_bytes.to_vec()))
    } else {
        body_bytes.clone()
    };

    // 5. 发往上游（若由自动断点或 stream_options 注入触发上游 400，则透明回退原样重发一次）
    let mut upstream_resp = match send_upstream(
        &engine.http_client,
        method.clone(),
        &route.upstream_url,
        &headers,
        outbound_bytes.clone(),
    )
    .await
    {
        Ok(r) => r,
        Err(e) => {
            return (
                StatusCode::BAD_GATEWAY,
                axum::Json(serde_json::json!({ "error": format!("Upstream error: {e}") })),
            )
                .into_response();
        }
    };

    let mut used_raw_fallback = false;
    if upstream_resp.status() == StatusCode::BAD_REQUEST
        && (rewrite.action.injected_breakpoints > 0 || rewrite.action.injected_stream_usage)
    {
        if rewrite.action.injected_stream_usage && rewrite.action.injected_breakpoints == 0 {
            engine
                .no_stream_usage_profiles
                .write()
                .insert(route.profile_name.clone());
        }
        if let Ok(retried) = send_upstream(
            &engine.http_client,
            method,
            &route.upstream_url,
            &headers,
            body_bytes.clone(),
        )
        .await
        {
            upstream_resp = retried;
            used_raw_fallback = true;
            rewrite.action.fallback_retried_raw = true;
            rewrite.action.warnings.push(
                "Upstream returned 400 after lossless injection; transparently retried with raw request."
                    .to_string(),
            );
        }
    }

    // 仅当护栏真正改写了提示词前缀（工具排序 / Schema 键序 / Anthropic 自动断点）时才启用双轨比对，
    // 单纯注入 OpenAI `stream_options.include_usage` 属于只读统计增强，不视为前缀护栏改写。
    let prefix_rewritten = !used_raw_fallback
        && (rewrite.action.stabilized_tools_order
            || rewrite.action.stabilized_schema_keys
            || rewrite.action.injected_breakpoints > 0);
    let (sent_parsed, sent_refs) = if prefix_rewritten {
        let sp = parse_request(protocol, &rewrite.body, explicit_session);
        let sr = persist_sections(&engine.store, &sp.sections);
        (sp, sr)
    } else {
        (raw_parsed.clone(), raw_refs.clone())
    };

    let resp_status = upstream_resp.status();
    let resp_headers = filter_response_headers(upstream_resp.headers());
    let is_sse = resp_headers
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.contains("text/event-stream"))
        || (sent_parsed.stream && resp_status.is_success());

    let ctx = FinalizeTurnContext {
        engine: Arc::clone(&engine),
        start,
        protocol,
        profile_name: route.profile_name,
        status_code: resp_status.as_u16(),
        sess_match,
        parent_turn,
        raw_parsed,
        raw_refs,
        sent_parsed,
        sent_refs,
        actually_rewritten: prefix_rewritten,
        action: rewrite.action,
        dry_run_breakpoint_tokens: rewrite.dry_run_breakpoint_tokens,
        auth_fp,
    };

    if is_sse {
        // 6a. 零缓冲 SSE Byte-Stream Tee：每块立刻写回客户端，旁路增量解析
        let (tx, rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(64);
        tokio::spawn(async move {
            let mut stream = upstream_resp.bytes_stream();
            let mut acc = SseAccumulator::new(protocol);
            let mut first_byte_ms: Option<u64> = None;

            while let Some(chunk_res) = stream.next().await {
                match chunk_res {
                    Ok(chunk) => {
                        if first_byte_ms.is_none() {
                            first_byte_ms = Some(ctx.start.elapsed().as_millis() as u64);
                        }
                        // 主路径先立即送往下游，绝不阻塞
                        let _ = tx.send(Ok(chunk.clone())).await;
                        acc.push_chunk(&chunk);
                    }
                    Err(e) => {
                        let _ = tx.send(Err(std::io::Error::other(e.to_string()))).await;
                        break;
                    }
                }
            }
            drop(tx);
            let (usage, summary, text) = acc.finalize();
            finalize_and_record(ctx, first_byte_ms, usage, summary, text);
        });

        let body = Body::from_stream(ReceiverStream::new(rx));
        let mut resp = Response::new(body);
        *resp.status_mut() = resp_status;
        *resp.headers_mut() = resp_headers;
        resp
    } else {
        // 6b. 非流式 JSON 响应
        let first_byte_ms = Some(start.elapsed().as_millis() as u64);
        let resp_bytes = upstream_resp.bytes().await.unwrap_or_default();
        let (usage, summary, text) = serde_json::from_slice::<Value>(&resp_bytes)
            .map(|v| parse_non_stream_response(protocol, &v))
            .unwrap_or_default();

        finalize_and_record(ctx, first_byte_ms, usage, summary, text);

        let mut resp = Response::new(Body::from(resp_bytes));
        *resp.status_mut() = resp_status;
        *resp.headers_mut() = resp_headers;
        resp
    }
}

struct FinalizeTurnContext {
    engine: Arc<NejiEngine>,
    start: Instant,
    protocol: WireProtocol,
    profile_name: String,
    status_code: u16,
    sess_match: crate::session::SessionMatch,
    parent_turn: Option<TurnRecord>,
    raw_parsed: crate::protocol::ParsedRequest,
    raw_refs: Vec<crate::types::SectionRef>,
    sent_parsed: crate::protocol::ParsedRequest,
    sent_refs: Vec<crate::types::SectionRef>,
    actually_rewritten: bool,
    action: GuardrailAction,
    dry_run_breakpoint_tokens: u64,
    auth_fp: Option<String>,
}

fn finalize_and_record(
    ctx: FinalizeTurnContext,
    first_byte_ms: Option<u64>,
    usage: TokenUsage,
    mut summary: ResponseSummary,
    response_text: String,
) {
    if !response_text.is_empty() {
        if let Ok(hash) = ctx.engine.store.put_blob(response_text.as_bytes()) {
            summary.text_blob_hash = Some(hash);
        }
    }

    let (min_cacheable, default_ttl) = {
        let pricing = ctx.engine.pricing.read();
        (
            pricing.min_cacheable_tokens(&ctx.sent_parsed.model, ctx.protocol),
            pricing.default_ttl_secs(&ctx.sent_parsed.model),
        )
    };

    let prev_sent_refs = ctx.parent_turn.as_ref().map(|p| p.sent_refs.as_slice());
    let prev_raw_refs = ctx.parent_turn.as_ref().map(|p| p.raw_refs.as_slice());
    let prev_actual_in = ctx
        .parent_turn
        .as_ref()
        .map(|p| p.usage.total_input_tokens())
        .filter(|&v| v > 0);

    // 双轨 Prefix Diff：同时分析发往上游的 sent 与原始入站的 raw
    let sent_diff = analyze_turn_diff(
        &ctx.engine.store,
        ctx.protocol,
        &ctx.sent_parsed.model,
        min_cacheable,
        default_ttl,
        ctx.sess_match.is_new_session,
        ctx.sess_match.prev_turn_at,
        prev_actual_in,
        prev_sent_refs,
        &ctx.sent_parsed,
        &ctx.sent_refs,
        &usage,
        false,
    );

    let raw_diff = if ctx.actually_rewritten {
        analyze_turn_diff(
            &ctx.engine.store,
            ctx.protocol,
            &ctx.raw_parsed.model,
            min_cacheable,
            default_ttl,
            ctx.sess_match.is_new_session,
            ctx.sess_match.prev_turn_at,
            prev_actual_in,
            prev_raw_refs,
            &ctx.raw_parsed,
            &ctx.raw_refs,
            &usage,
            true,
        )
    } else {
        sent_diff.clone()
    };

    let cost = ctx.engine.pricing.read().calculate_cost(
        &ctx.sent_parsed.model,
        &usage,
        sent_diff.status,
        raw_diff.status,
        sent_diff.expected_cacheable_prefix_tokens,
        ctx.dry_run_breakpoint_tokens,
    );

    let manual_map = ctx.engine.store.list_mcp_mappings().unwrap_or_default();
    let known_mcp = ctx.engine.known_mcp_servers.read().clone();
    let tools_snap = classify_tools(&ctx.raw_parsed.tools, &known_mcp, &manual_map);

    let mut notes = Vec::new();
    if let Some(n) = sent_diff.note {
        notes.push(n);
    }
    if let Some(h) = ctx.sess_match.cross_session_drift_hint {
        notes.push(h);
    }
    if raw_diff.status.is_avoidable_miss() && !sent_diff.status.is_avoidable_miss() {
        notes.push(format!(
            "Lossless stabilizer shielded an inbound `{}` miss from hitting upstream; consider fixing source serialization before running without Neji.",
            raw_diff.status.as_str()
        ));
    }

    let turn_id = format!("turn_{}", &Uuid::new_v4().simple().to_string()[..12]);
    let fix_prompt = sent_diff.fix_prompt.or(raw_diff.fix_prompt);

    let turn = TurnRecord {
        id: turn_id.clone(),
        session_id: ctx.sess_match.session_id.clone(),
        parent_turn_id: ctx.sess_match.parent_turn_id,
        turn_index: ctx.sess_match.turn_index,
        created_at: Utc::now(),
        latency_ms: ctx.start.elapsed().as_millis() as u64,
        first_byte_ms,
        protocol: ctx.protocol,
        profile: ctx.profile_name.clone(),
        model: ctx.sent_parsed.model.clone(),
        stream: ctx.sent_parsed.stream,
        status_code: ctx.status_code,
        usage,
        cost,
        cache_status: sent_diff.status,
        raw_cache_status: raw_diff.status,
        expected_cacheable_prefix_tokens: sent_diff.expected_cacheable_prefix_tokens,
        first_divergence: sent_diff.first_divergence,
        raw_first_divergence: raw_diff.first_divergence,
        raw_refs: ctx.raw_refs,
        sent_refs: ctx.sent_refs.clone(),
        response_summary: summary.clone(),
        tools: tools_snap,
        guardrail: ctx.action,
        fix_prompt,
        notes,
    };

    let _ =
        ctx.engine
            .store
            .record_turn(&turn, ctx.engine.source, &ctx.raw_parsed.first_user_preview);

    ctx.engine.sessions.record_completion(
        &ctx.sess_match.session_id,
        &turn_id,
        ctx.sess_match.turn_index,
        &ctx.sent_parsed,
        &ctx.profile_name,
        ctx.sent_refs,
        summary.response_id,
        ctx.auth_fp.as_deref(),
    );

    let today: TodaySummary = ctx.engine.store.today_summary().unwrap_or_default();
    ctx.engine.event_bus.publish(RealtimeEvent::TurnRecorded {
        turn: Box::new(turn),
        today,
    });
}

async fn passthrough_raw(
    engine: &NejiEngine,
    method: Method,
    upstream_url: &str,
    headers: &HeaderMap,
    body: Bytes,
) -> Response {
    match send_upstream(&engine.http_client, method, upstream_url, headers, body).await {
        Ok(resp) => {
            let status = resp.status();
            let resp_headers = filter_response_headers(resp.headers());
            let stream = resp.bytes_stream();
            let mut out = Response::new(Body::from_stream(stream));
            *out.status_mut() = status;
            *out.headers_mut() = resp_headers;
            out
        }
        Err(e) => (
            StatusCode::BAD_GATEWAY,
            axum::Json(serde_json::json!({ "error": format!("Upstream error: {e}") })),
        )
            .into_response(),
    }
}

async fn send_upstream(
    client: &reqwest::Client,
    method: Method,
    upstream_url: &str,
    incoming_headers: &HeaderMap,
    body: Bytes,
) -> Result<reqwest::Response, reqwest::Error> {
    let mut req = client.request(method, upstream_url);
    for (name, value) in incoming_headers {
        let lower = name.as_str().to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "host"
                | "content-length"
                | "connection"
                | "transfer-encoding"
                | "accept-encoding"
                | "x-neji-session"
        ) {
            continue;
        }
        req = req.header(name, value);
    }
    if !body.is_empty() {
        req = req.body(body);
    }
    req.send().await
}

fn filter_response_headers(incoming: &HeaderMap) -> HeaderMap {
    let mut out = HeaderMap::new();
    for (name, value) in incoming {
        let lower = name.as_str().to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "transfer-encoding" | "connection" | "content-length" | "content-encoding"
        ) {
            continue;
        }
        out.append(name, value.clone());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::GuardMode;
    use axum::routing::post;
    use serde_json::json;
    use tokio::net::TcpListener;

    /// 端到端集成测试：Mock Anthropic 上游验证零缓冲 SSE、工具乱序 Miss -> 开启无损稳缓存变绿、以及鉴权头绝不落盘。
    #[tokio::test]
    async fn e2e_mock_anthropic_cache_miss_stabilizer_and_zero_key_leak() {
        // 1. 启动本地模拟 Anthropic 上游（严格按字节前缀哈希决定 cache_read / cache_write）
        let last_prefix = Arc::new(RwLock::new(String::new()));
        let last_prefix_clone = Arc::clone(&last_prefix);

        let mock_app = Router::new().route(
            "/v1/messages",
            post(move |axum::Json(body): axum::Json<Value>| {
                let last = Arc::clone(&last_prefix_clone);
                async move {
                    let prefix_str = format!(
                        "{}|{}",
                        serde_json::to_string(&body["tools"]).unwrap_or_default(),
                        serde_json::to_string(&body["system"]).unwrap_or_default()
                    );
                    let mut guard = last.write();
                    let is_hit = !guard.is_empty() && *guard == prefix_str;
                    *guard = prefix_str;
                    drop(guard);

                    let (in_tok, write_tok, read_tok) = if is_hit {
                        (120, 0, 100_000)
                    } else {
                        (120, 100_000, 0)
                    };

                    if body.get("stream").and_then(|v| v.as_bool()) == Some(true) {
                        let sse = format!(
                            "event: message_start\ndata: {{\"type\":\"message_start\",\"message\":{{\"id\":\"msg_s\",\"usage\":{{\"input_tokens\":{in_tok},\"cache_creation_input_tokens\":{write_tok},\"cache_read_input_tokens\":{read_tok},\"output_tokens\":1}}}}}}\n\n\
                             event: content_block_start\ndata: {{\"type\":\"content_block_start\",\"index\":0,\"content_block\":{{\"type\":\"text\",\"text\":\"ok\"}}}}\n\n\
                             event: message_delta\ndata: {{\"type\":\"message_delta\",\"delta\":{{\"stop_reason\":\"end_turn\"}},\"usage\":{{\"output_tokens\":10}}}}\n\n"
                        );
                        (
                            [(http::header::CONTENT_TYPE, "text/event-stream")],
                            sse,
                        )
                            .into_response()
                    } else {
                        axum::Json(json!({
                            "id": "msg_1",
                            "type": "message",
                            "role": "assistant",
                            "content": [{"type": "text", "text": "ok"}],
                            "stop_reason": "end_turn",
                            "usage": {
                                "input_tokens": in_tok,
                                "cache_creation_input_tokens": write_tok,
                                "cache_read_input_tokens": read_tok,
                                "output_tokens": 10
                            }
                        }))
                        .into_response()
                    }
                }
            }),
        );

        let mock_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mock_addr = mock_listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(mock_listener, mock_app).await.unwrap();
        });

        // 2. 启动 Neji 代理指向 Mock 上游
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("neji-test.db");
        let store = Arc::new(Store::open_sqlite(&db_path).unwrap());
        let cfg = NejiConfig {
            default_anthropic_upstream: format!("http://{mock_addr}"),
            ..Default::default()
        };
        let engine = NejiEngine::new(cfg, None, store, SessionSource::Interactive);

        let proxy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_addr = proxy_listener.local_addr().unwrap();
        let proxy_router = engine.proxy_router();
        tokio::spawn(async move {
            axum::serve(proxy_listener, proxy_router).await.unwrap();
        });

        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let secret_key = "sk-ant-super-secret-do-not-store-99999";
        let big_desc = "Detailed MCP tool documentation. ".repeat(200);

        // Turn 1 (冷启动)：工具顺序 [alpha, beta]
        let req1 = json!({
            "model": "claude-sonnet-4-5",
            "stream": true,
            "tools": [
                {"name": "alpha", "description": big_desc, "input_schema": {"type": "object", "properties": {"a": {}, "b": {}}}},
                {"name": "beta", "description": big_desc, "input_schema": {"type": "object"}, "cache_control": {"type": "ephemeral"}}
            ],
            "system": [{"type": "text", "text": "Static prompt", "cache_control": {"type": "ephemeral"}}],
            "messages": [{"role": "user", "content": "turn 1"}]
        });
        let r1 = client
            .post(format!("http://{proxy_addr}/v1/messages"))
            .header("x-api-key", secret_key)
            .header("x-neji-session", "demo-s1")
            .json(&req1)
            .send()
            .await
            .unwrap();
        assert_eq!(r1.status(), 200);
        let _ = r1.text().await.unwrap();

        // Turn 2 (未开护栏)：工具乱序 [beta, alpha] -> 打穿缓存！
        let req2 = json!({
            "model": "claude-sonnet-4-5",
            "stream": true,
            "tools": [
                {"name": "beta", "description": big_desc, "input_schema": {"type": "object"}},
                {"name": "alpha", "description": big_desc, "input_schema": {"type": "object", "properties": {"b": {}, "a": {}}}, "cache_control": {"type": "ephemeral"}}
            ],
            "system": [{"type": "text", "text": "Static prompt", "cache_control": {"type": "ephemeral"}}],
            "messages": [
                {"role": "user", "content": "turn 1"},
                {"role": "assistant", "content": "ok"},
                {"role": "user", "content": "turn 2"}
            ]
        });
        let r2 = client
            .post(format!("http://{proxy_addr}/v1/messages"))
            .header("x-api-key", secret_key)
            .header("x-neji-session", "demo-s1")
            .json(&req2)
            .send()
            .await
            .unwrap();
        assert_eq!(r2.status(), 200);
        let _ = r2.text().await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;

        // Turn 3：开启无损稳缓存（排序 + schema key 规范化），先稳定一次，再 Turn 4 用乱序验证直接变绿！
        let mut guardrails = engine.config.read().guardrails.clone();
        guardrails.stabilize_tools_order = true;
        guardrails.stabilize_schema_keys = true;
        engine.update_guardrails(guardrails).unwrap();

        let _ = client
            .post(format!("http://{proxy_addr}/v1/messages"))
            .header("x-api-key", secret_key)
            .header("x-neji-session", "demo-s1")
            .json(&req1)
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(60)).await;

        let _ = client
            .post(format!("http://{proxy_addr}/v1/messages"))
            .header("x-api-key", secret_key)
            .header("x-neji-session", "demo-s1")
            .json(&req2)
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;

        let sessions = engine.store.list_sessions(10).unwrap();
        assert_eq!(sessions.len(), 1);
        let turns = engine.store.get_session_turns(&sessions[0].id).unwrap();
        assert_eq!(turns.len(), 4);
        assert_eq!(turns[0].cache_status, CacheStatus::ColdStart);
        assert_eq!(turns[1].cache_status, CacheStatus::MissKeyOrToolOrder);
        // Turn 4 入站 raw 是乱序，但护栏稳定化后上游 100% 命中缓存变绿且计入 prevented_waste_usd！
        assert_eq!(turns[3].cache_status, CacheStatus::Hit);
        assert_eq!(turns[3].raw_cache_status, CacheStatus::MissKeyOrToolOrder);
        assert!(turns[3].cost.prevented_waste_usd.unwrap_or(0.0) > 0.20);
        assert!(turns[3].cost.actual_cost_usd.unwrap() < 0.05);

        // 验证数据库文件绝对不包含任何明文 API Key
        let raw_db_bytes = std::fs::read(&db_path).unwrap();
        let db_lossy = String::from_utf8_lossy(&raw_db_bytes);
        assert!(
            !db_lossy.contains(secret_key),
            "API Key 绝不可落盘进 SQLite"
        );
    }

    #[tokio::test]
    async fn e2e_budget_circuit_breaker_returns_standard_429() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open_sqlite(&dir.path().join("cb.db")).unwrap());
        let mut cfg = NejiConfig::default();
        cfg.guardrails.guard_mode = GuardMode::Block;
        cfg.guardrails.session_cap_usd = Some(0.01);
        let engine = NejiEngine::new(cfg, None, store, SessionSource::Interactive);

        // 预先记录一条已花费 $0.05 的轮次触发会话超预算
        let seeded_turn = TurnRecord {
            id: "t_seed".into(),
            session_id: "sess_cap".into(),
            parent_turn_id: None,
            turn_index: 1,
            created_at: Utc::now(),
            latency_ms: 10,
            first_byte_ms: Some(5),
            protocol: WireProtocol::Anthropic,
            profile: "default".into(),
            model: "claude-sonnet-4-5".into(),
            stream: false,
            status_code: 200,
            usage: TokenUsage::default(),
            cost: crate::types::CostBreakdown {
                unpriced: false,
                actual_cost_usd: Some(0.05),
                ..Default::default()
            },
            cache_status: CacheStatus::ColdStart,
            raw_cache_status: CacheStatus::ColdStart,
            expected_cacheable_prefix_tokens: 0,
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
        engine
            .store
            .record_turn(&seeded_turn, SessionSource::Interactive, "cap test")
            .unwrap();
        let seed_parsed = parse_request(
            WireProtocol::Anthropic,
            &json!({"model": "claude-sonnet-4-5", "messages": [{"role": "user", "content": "hi"}]}),
            Some("cap-key".into()),
        );
        engine.sessions.record_completion(
            "sess_cap",
            "t_seed",
            1,
            &seed_parsed,
            "default",
            vec![],
            None,
            None,
        );

        let proxy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_addr = proxy_listener.local_addr().unwrap();
        let router = engine.proxy_router();
        tokio::spawn(async move {
            axum::serve(proxy_listener, router).await.unwrap();
        });

        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let resp = client
            .post(format!("http://{proxy_addr}/v1/messages"))
            .header("x-neji-session", "cap-key")
            .json(&json!({"model": "claude-sonnet-4-5", "messages": [{"role": "user", "content": "next"}]}))
            .send()
            .await
            .unwrap();

        assert_eq!(resp.status(), 429);
        assert_eq!(
            resp.headers()
                .get("x-neji-tripped")
                .and_then(|v| v.to_str().ok()),
            Some("session_budget_cap")
        );
        let body: Value = resp.json().await.unwrap();
        assert_eq!(body["type"], "error");
        assert_eq!(body["error"]["type"], "rate_limit_error");
    }
}
