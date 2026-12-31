//! Neji 核心引擎 crate（零 GUI 依赖，供 `neji-cli` 与 `src-tauri` 共同内嵌）。

pub mod config;
pub mod control;
pub mod diff;
pub mod event_bus;
pub mod guardrail;
pub mod mcp_audit;
pub mod pricing;
pub mod protocol;
pub mod proxy;
pub mod session;
pub mod storage;
pub mod types;
