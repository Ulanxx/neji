//! Tauri 2 前端 IPC Commands（与 `src/transport/index.ts` 一一对应）。

use crate::tray::update_tray;
use neji_core::config::{GuardrailConfig, NejiConfig};
use neji_core::pricing::ModelPrice;
use neji_core::proxy::NejiEngine;
use neji_core::types::{McpServerAudit, RuntimeStatus, SessionSummary, TurnRecord};
use std::sync::Arc;
use tauri::{AppHandle, Emitter, Manager, State};

pub struct DesktopState {
    pub engine: Arc<NejiEngine>,
}

#[tauri::command]
pub fn neji_get_status(state: State<'_, DesktopState>) -> RuntimeStatus {
    state.engine.runtime_status()
}

#[tauri::command]
pub fn neji_list_sessions(
    state: State<'_, DesktopState>,
    limit: Option<usize>,
) -> Result<Vec<SessionSummary>, String> {
    state
        .engine
        .store
        .list_sessions(limit.unwrap_or(60))
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub fn neji_get_session_turns(
    state: State<'_, DesktopState>,
    session_id: String,
) -> Result<Vec<TurnRecord>, String> {
    state
        .engine
        .store
        .get_session_turns(&session_id)
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub fn neji_recent_turns(
    state: State<'_, DesktopState>,
    limit: Option<usize>,
) -> Result<Vec<TurnRecord>, String> {
    state
        .engine
        .store
        .recent_turns(limit.unwrap_or(20))
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub fn neji_get_blob_text(
    state: State<'_, DesktopState>,
    hash: String,
) -> Result<Option<String>, String> {
    state
        .engine
        .store
        .get_blob_text(&hash)
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub fn neji_get_mcp_audit(
    state: State<'_, DesktopState>,
    session_id: Option<String>,
    since_days: Option<u32>,
) -> Result<Vec<McpServerAudit>, String> {
    state
        .engine
        .store
        .mcp_audit(session_id.as_deref(), since_days)
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub fn neji_get_config(state: State<'_, DesktopState>) -> NejiConfig {
    state.engine.config.read().clone()
}

#[tauri::command]
pub fn neji_set_config(
    app: AppHandle,
    state: State<'_, DesktopState>,
    config: NejiConfig,
) -> Result<RuntimeStatus, String> {
    let metric = config.tray_metric;
    state.engine.update_config(config)?;
    let status = state.engine.runtime_status();
    update_tray(&app, &status.today, metric);
    Ok(status)
}

#[tauri::command]
pub fn neji_set_guardrails(
    state: State<'_, DesktopState>,
    guardrails: GuardrailConfig,
) -> Result<RuntimeStatus, String> {
    state.engine.update_guardrails(guardrails)?;
    Ok(state.engine.runtime_status())
}

#[tauri::command]
pub fn neji_apply_override(
    state: State<'_, DesktopState>,
    session_id: String,
    allow_once: u32,
    add_budget_usd: f64,
    ignore_loop_turns: u32,
) -> RuntimeStatus {
    state.engine.apply_session_override(
        &session_id,
        allow_once,
        add_budget_usd,
        ignore_loop_turns,
    );
    state.engine.runtime_status()
}

#[tauri::command]
pub fn neji_list_pricing(state: State<'_, DesktopState>) -> Vec<ModelPrice> {
    state.engine.pricing.read().all_known_prices()
}

#[tauri::command]
pub fn neji_set_custom_price(
    state: State<'_, DesktopState>,
    model: String,
    price: ModelPrice,
) -> Result<Vec<ModelPrice>, String> {
    state.engine.set_custom_price(model, price)?;
    Ok(state.engine.pricing.read().all_known_prices())
}

#[tauri::command]
pub fn neji_set_mcp_mapping(
    state: State<'_, DesktopState>,
    tool_name: String,
    server_group: String,
) -> Result<(), String> {
    state.engine.set_mcp_mapping(&tool_name, &server_group)
}

#[tauri::command]
pub fn neji_clear_telemetry(app: AppHandle, state: State<'_, DesktopState>) -> Result<(), String> {
    state.engine.clear_telemetry()?;
    let status = state.engine.runtime_status();
    let metric = state.engine.config.read().tray_metric;
    update_tray(&app, &status.today, metric);
    Ok(())
}

#[tauri::command]
pub fn neji_open_main_window(
    app: AppHandle,
    session_id: Option<String>,
    turn_id: Option<String>,
) -> Result<(), String> {
    if let Some(pop) = app.get_webview_window("popover") {
        let _ = pop.hide();
    }
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.show();
        let _ = win.unminimize();
        let _ = win.set_focus();
    }
    if session_id.is_some() || turn_id.is_some() {
        let _ = app.emit_to(
            "main",
            "neji://navigate",
            serde_json::json!({ "session_id": session_id, "turn_id": turn_id }),
        );
    }
    Ok(())
}
