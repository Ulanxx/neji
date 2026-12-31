//! Neji macOS 原生菜单栏应用入口：内嵌 `neji-core` 代理、控制面、实时事件桥接与关窗保活。

mod commands;
mod tray;

use commands::DesktopState;
use neji_core::config::{
    default_config_path, default_data_dir, default_db_path, default_runtime_path, NejiConfig,
};
use neji_core::control::{control_api_router, ControlState, RuntimeMetadata};
use neji_core::proxy::NejiEngine;
use neji_core::storage::Store;
use neji_core::types::{RealtimeEvent, SessionSource};
use std::sync::Arc;
use tauri::{Emitter, Manager, WindowEvent};
use tokio::net::TcpListener;
use tray::{setup_tray, update_tray};

pub fn run() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .with_target(false)
        .init();

    let data_dir = default_data_dir();
    let config_path = default_config_path(&data_dir);
    let runtime_path = default_runtime_path(&data_dir);
    let cfg = NejiConfig::load_or_default(&config_path);

    let store = if cfg.ephemeral_mode {
        Arc::new(Store::new_ephemeral())
    } else {
        let db = default_db_path(&data_dir);
        let s = Store::open_sqlite(&db).expect("无法打开 Neji 本地 SQLite 数据库");
        let _ = s.prune(cfg.retention_days, cfg.max_db_mb);
        Arc::new(s)
    };

    let engine = NejiEngine::new(
        cfg.clone(),
        Some(config_path),
        store,
        SessionSource::Interactive,
    );

    let engine_for_bg = Arc::clone(&engine);
    let rt_path_for_bg = runtime_path.clone();
    let rt_path_for_tray = runtime_path.clone();

    tauri::Builder::default()
        .manage(DesktopState {
            engine: Arc::clone(&engine),
        })
        .setup(move |app| {
            setup_tray(app.handle(), rt_path_for_tray)?;

            // Popover 失焦自动收起，主窗口关闭时隐藏而非退出以维持菜单栏代理常驻
            if let Some(pop) = app.get_webview_window("popover") {
                let pop_clone = pop.clone();
                pop.on_window_event(move |ev| {
                    if let WindowEvent::Focused(false) = ev {
                        let _ = pop_clone.hide();
                    }
                });
            }
            if let Some(main_win) = app.get_webview_window("main") {
                let main_clone = main_win.clone();
                main_win.on_window_event(move |ev| {
                    if let WindowEvent::CloseRequested { api, .. } = ev {
                        api.prevent_close();
                        let _ = main_clone.hide();
                    }
                });
            }

            // 后台启动内嵌代理与本地控制面，并将实时事件推送给两个 WebView 和顶部菜单栏
            let app_handle = app.handle().clone();
            let desired_port = cfg.listen_port;
            tauri::async_runtime::spawn(async move {
                let proxy_listener = match TcpListener::bind(("127.0.0.1", desired_port)).await {
                    Ok(l) => l,
                    Err(_) => TcpListener::bind(("127.0.0.1", 0))
                        .await
                        .expect("绑定本地代理回环端口失败"),
                };
                let proxy_addr = proxy_listener.local_addr().unwrap().to_string();

                let ctrl_listener = TcpListener::bind(("127.0.0.1", 0))
                    .await
                    .expect("绑定控制面端口失败");
                let control_addr = ctrl_listener.local_addr().unwrap().to_string();
                let control_token = RuntimeMetadata::generate_token();

                *engine_for_bg.proxy_addr.write() = proxy_addr.clone();
                *engine_for_bg.control_addr.write() = control_addr.clone();

                let meta = RuntimeMetadata {
                    pid: std::process::id(),
                    proxy_addr,
                    control_addr,
                    control_token: control_token.clone(),
                    ephemeral: engine_for_bg.store.is_ephemeral(),
                    db_path: engine_for_bg
                        .store
                        .db_path()
                        .map(|p| p.to_string_lossy().to_string()),
                    started_at: engine_for_bg.started_at,
                };
                let _ = meta.save(&rt_path_for_bg);

                // 启动代理与控制面服务
                let proxy_router = engine_for_bg.proxy_router();
                tokio::spawn(async move {
                    let _ = axum::serve(proxy_listener, proxy_router).await;
                });
                let ctrl_router = control_api_router(ControlState {
                    engine: Arc::clone(&engine_for_bg),
                    token: control_token,
                    runtime_path: Some(rt_path_for_bg),
                });
                tokio::spawn(async move {
                    let _ = axum::serve(ctrl_listener, ctrl_router).await;
                });

                // 初始化菜单栏数字与图标
                let initial_today = engine_for_bg.store.today_summary().unwrap_or_default();
                let init_metric = engine_for_bg.config.read().tray_metric;
                update_tray(&app_handle, &initial_today, init_metric);

                // 订阅引擎事件总线 -> 同步推送到前端窗口并刷新顶部菜单栏
                let mut rx = engine_for_bg.event_bus.subscribe();
                while let Ok(ev) = rx.recv().await {
                    match &ev {
                        RealtimeEvent::TurnRecorded { today, .. }
                        | RealtimeEvent::GuardrailAlert { today, .. } => {
                            let metric = engine_for_bg.config.read().tray_metric;
                            update_tray(&app_handle, today, metric);
                        }
                        RealtimeEvent::DataCleared => {
                            let today = engine_for_bg.store.today_summary().unwrap_or_default();
                            let metric = engine_for_bg.config.read().tray_metric;
                            update_tray(&app_handle, &today, metric);
                        }
                        RealtimeEvent::ConfigUpdated => {}
                    }
                    let _ = app_handle.emit("neji://event", &ev);
                }
            });

            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::neji_get_status,
            commands::neji_list_sessions,
            commands::neji_get_session_turns,
            commands::neji_recent_turns,
            commands::neji_get_blob_text,
            commands::neji_get_mcp_audit,
            commands::neji_get_config,
            commands::neji_set_config,
            commands::neji_set_guardrails,
            commands::neji_apply_override,
            commands::neji_list_pricing,
            commands::neji_set_custom_price,
            commands::neji_set_mcp_mapping,
            commands::neji_clear_telemetry,
            commands::neji_open_main_window,
        ])
        .run(tauri::generate_context!())
        .expect("启动 Neji 桌面应用失败");
}
