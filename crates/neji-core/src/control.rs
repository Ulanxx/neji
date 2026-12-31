//! 本地控制面（runtime.json 单主检测 + 受 token 保护回环控制 API 与 SSE 实时事件流）。
//!
//! 使 `neji status`、`neji start --ui` 与 Tauri 桌面 App 可跨进程无缝观测与控制（含 Ephemeral 纯内存模式）。

use crate::config::{GuardrailConfig, NejiConfig};
use crate::pricing::ModelPrice;
use crate::proxy::NejiEngine;
use crate::types::{RealtimeEvent, RuntimeStatus};
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use futures_util::Stream;
use serde::{Deserialize, Serialize};
use std::convert::Infallible;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio_stream::wrappers::BroadcastStream;
use tokio_stream::StreamExt;
use uuid::Uuid;

/// 写入数据目录 `runtime.json` 的运行实例元数据。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuntimeMetadata {
    pub pid: u32,
    pub proxy_addr: String,
    pub control_addr: String,
    pub control_token: String,
    pub ephemeral: bool,
    pub db_path: Option<String>,
    pub started_at: DateTime<Utc>,
}

impl RuntimeMetadata {
    pub fn generate_token() -> String {
        format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
    }

    pub fn load(path: &Path) -> Option<Self> {
        let raw = std::fs::read_to_string(path).ok()?;
        serde_json::from_str(&raw).ok()
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let raw = serde_json::to_string_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, raw)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
        }
        std::fs::rename(tmp, path)?;
        Ok(())
    }

    pub fn remove_if_owned(path: &Path, expected_pid: u32) {
        if let Some(meta) = Self::load(path) {
            if meta.pid == expected_pid {
                let _ = std::fs::remove_file(path);
            }
        }
    }
}

/// 探测已有常驻控制面是否存活并返回最新 `RuntimeStatus`。
pub async fn probe_running_instance(
    runtime_path: &Path,
) -> Option<(RuntimeMetadata, RuntimeStatus)> {
    let meta = RuntimeMetadata::load(runtime_path)?;
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(std::time::Duration::from_millis(600))
        .build()
        .ok()?;
    let url = format!("http://{}/api/status", meta.control_addr);
    let resp = client
        .get(&url)
        .header("x-neji-token", &meta.control_token)
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let status = resp.json::<RuntimeStatus>().await.ok()?;
    Some((meta, status))
}

#[derive(Clone)]
pub struct ControlState {
    pub engine: Arc<NejiEngine>,
    pub token: String,
    pub runtime_path: Option<PathBuf>,
}

/// 构建受 token 与本地回环 Origin 保护的控制面 API Router。
pub fn control_api_router(state: ControlState) -> Router {
    Router::new()
        .route("/api/health", get(api_health))
        .route("/api/status", get(api_status))
        .route("/api/sessions", get(api_sessions))
        .route("/api/sessions/{id}/turns", get(api_session_turns))
        .route("/api/turns/recent", get(api_recent_turns))
        .route("/api/blobs/{hash}", get(api_blob))
        .route("/api/mcp-audit", get(api_mcp_audit))
        .route("/api/config", get(api_get_config).post(api_set_config))
        .route("/api/guardrails", post(api_set_guardrails))
        .route("/api/override", post(api_override))
        .route("/api/pricing", get(api_get_pricing).post(api_set_pricing))
        .route("/api/mcp-mapping", post(api_set_mcp_mapping))
        .route("/api/clear", post(api_clear))
        .route("/api/events", get(api_events))
        .with_state(state)
}

#[derive(Deserialize, Default)]
struct TokenQuery {
    token: Option<String>,
    limit: Option<usize>,
    session_id: Option<String>,
    since_days: Option<u32>,
}

fn check_auth(
    state: &ControlState,
    headers: &HeaderMap,
    query_token: Option<&str>,
) -> Result<(), StatusCode> {
    // 校验 Origin 防止恶意网页跨站访问本地回环控制 API
    if let Some(origin) = headers.get("origin").and_then(|v| v.to_str().ok()) {
        let ok_origin = origin.starts_with("http://127.0.0.1:")
            || origin.starts_with("http://localhost:")
            || origin.starts_with("tauri://")
            || origin == "http://tauri.localhost"
            || origin == "https://tauri.localhost";
        if !ok_origin {
            return Err(StatusCode::FORBIDDEN);
        }
    }

    let provided = headers
        .get("x-neji-token")
        .and_then(|v| v.to_str().ok())
        .or(query_token);
    if provided == Some(state.token.as_str()) {
        Ok(())
    } else {
        Err(StatusCode::UNAUTHORIZED)
    }
}

async fn api_health() -> impl IntoResponse {
    Json(serde_json::json!({ "ok": true, "app": "neji" }))
}

async fn api_status(
    State(state): State<ControlState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
) -> impl IntoResponse {
    if let Err(code) = check_auth(&state, &headers, q.token.as_deref()) {
        return code.into_response();
    }
    Json(state.engine.runtime_status()).into_response()
}

async fn api_sessions(
    State(state): State<ControlState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
) -> impl IntoResponse {
    if let Err(code) = check_auth(&state, &headers, q.token.as_deref()) {
        return code.into_response();
    }
    let limit = q.limit.unwrap_or(50).min(500);
    match state.engine.store.list_sessions(limit) {
        Ok(list) => Json(list).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn api_session_turns(
    State(state): State<ControlState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    AxumPath(id): AxumPath<String>,
) -> impl IntoResponse {
    if let Err(code) = check_auth(&state, &headers, q.token.as_deref()) {
        return code.into_response();
    }
    match state.engine.store.get_session_turns(&id) {
        Ok(turns) => Json(turns).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn api_recent_turns(
    State(state): State<ControlState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
) -> impl IntoResponse {
    if let Err(code) = check_auth(&state, &headers, q.token.as_deref()) {
        return code.into_response();
    }
    let limit = q.limit.unwrap_or(20).min(200);
    match state.engine.store.recent_turns(limit) {
        Ok(turns) => Json(turns).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn api_blob(
    State(state): State<ControlState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    AxumPath(hash): AxumPath<String>,
) -> impl IntoResponse {
    if let Err(code) = check_auth(&state, &headers, q.token.as_deref()) {
        return code.into_response();
    }
    match state.engine.store.get_blob_text(&hash) {
        Ok(Some(text)) => Json(serde_json::json!({ "hash": hash, "text": text })).into_response(),
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn api_mcp_audit(
    State(state): State<ControlState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
) -> impl IntoResponse {
    if let Err(code) = check_auth(&state, &headers, q.token.as_deref()) {
        return code.into_response();
    }
    match state
        .engine
        .store
        .mcp_audit(q.session_id.as_deref(), q.since_days)
    {
        Ok(audit) => Json(audit).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn api_get_config(
    State(state): State<ControlState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
) -> impl IntoResponse {
    if let Err(code) = check_auth(&state, &headers, q.token.as_deref()) {
        return code.into_response();
    }
    Json(state.engine.config.read().clone()).into_response()
}

async fn api_set_config(
    State(state): State<ControlState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    Json(new_cfg): Json<NejiConfig>,
) -> impl IntoResponse {
    if let Err(code) = check_auth(&state, &headers, q.token.as_deref()) {
        return code.into_response();
    }
    match state.engine.update_config(new_cfg) {
        Ok(()) => Json(state.engine.runtime_status()).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, e).into_response(),
    }
}

async fn api_set_guardrails(
    State(state): State<ControlState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    Json(guardrails): Json<GuardrailConfig>,
) -> impl IntoResponse {
    if let Err(code) = check_auth(&state, &headers, q.token.as_deref()) {
        return code.into_response();
    }
    match state.engine.update_guardrails(guardrails) {
        Ok(()) => Json(state.engine.runtime_status()).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, e).into_response(),
    }
}

#[derive(Deserialize)]
struct OverridePayload {
    session_id: String,
    #[serde(default)]
    allow_once: u32,
    #[serde(default)]
    add_budget_usd: f64,
    #[serde(default)]
    ignore_loop_turns: u32,
}

async fn api_override(
    State(state): State<ControlState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    Json(payload): Json<OverridePayload>,
) -> impl IntoResponse {
    if let Err(code) = check_auth(&state, &headers, q.token.as_deref()) {
        return code.into_response();
    }
    state.engine.apply_session_override(
        &payload.session_id,
        payload.allow_once,
        payload.add_budget_usd,
        payload.ignore_loop_turns,
    );
    Json(state.engine.runtime_status()).into_response()
}

async fn api_get_pricing(
    State(state): State<ControlState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
) -> impl IntoResponse {
    if let Err(code) = check_auth(&state, &headers, q.token.as_deref()) {
        return code.into_response();
    }
    let prices = state.engine.pricing.read().all_known_prices();
    Json(prices).into_response()
}

#[derive(Deserialize)]
struct SetPricePayload {
    model: String,
    price: ModelPrice,
}

async fn api_set_pricing(
    State(state): State<ControlState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    Json(payload): Json<SetPricePayload>,
) -> impl IntoResponse {
    if let Err(code) = check_auth(&state, &headers, q.token.as_deref()) {
        return code.into_response();
    }
    match state.engine.set_custom_price(payload.model, payload.price) {
        Ok(()) => Json(state.engine.pricing.read().all_known_prices()).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, e).into_response(),
    }
}

#[derive(Deserialize)]
struct SetMappingPayload {
    tool_name: String,
    server_group: String,
}

async fn api_set_mcp_mapping(
    State(state): State<ControlState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    Json(payload): Json<SetMappingPayload>,
) -> impl IntoResponse {
    if let Err(code) = check_auth(&state, &headers, q.token.as_deref()) {
        return code.into_response();
    }
    match state
        .engine
        .set_mcp_mapping(&payload.tool_name, &payload.server_group)
    {
        Ok(()) => Json(serde_json::json!({ "ok": true })).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, e).into_response(),
    }
}

async fn api_clear(
    State(state): State<ControlState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
) -> impl IntoResponse {
    if let Err(code) = check_auth(&state, &headers, q.token.as_deref()) {
        return code.into_response();
    }
    match state.engine.clear_telemetry() {
        Ok(()) => Json(serde_json::json!({ "ok": true })).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e).into_response(),
    }
}

async fn api_events(
    State(state): State<ControlState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, StatusCode> {
    check_auth(&state, &headers, q.token.as_deref())?;
    let rx = state.engine.event_bus.subscribe();
    let stream = BroadcastStream::new(rx).filter_map(|item| {
        let ev: RealtimeEvent = item.ok()?;
        let json = serde_json::to_string(&ev).ok()?;
        Some(Ok(Event::default().data(json)))
    });
    Ok(Sse::new(stream).keep_alive(KeepAlive::default()))
}
