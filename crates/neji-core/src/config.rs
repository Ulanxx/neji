//! Neji 配置管理、命名上游 Profile 与三态护栏策略。

use crate::types::{CacheDialect, GuardMode, WireProtocol};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// 命名上游 Profile（支持 OpenRouter / 自建 Relay / 私有兼容端点）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpstreamProfile {
    pub upstream_base_url: String,
    pub wire_protocol: WireProtocol,
    #[serde(default)]
    pub cache_dialect: CacheDialect,
}

/// 无损护栏与三态熔断配置。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GuardrailConfig {
    /// 确定性工具数组排序（自动保护 Anthropic 已有 cache_control 断点语义）。
    #[serde(default)]
    pub stabilize_tools_order: bool,
    /// 递归 JSON Schema Object key 字典序规范化（100% 语义等价）。
    #[serde(default)]
    pub stabilize_schema_keys: bool,
    /// Anthropic 自动补齐 cache_control 断点（仅原生 anthropic 生效，严格守 4 断点上限）。
    #[serde(default)]
    pub auto_breakpoints: bool,
    /// 自动断点仅 Dry-Run 模拟省钱，不修改出站请求。
    #[serde(default = "default_true")]
    pub auto_breakpoints_dry_run: bool,
    /// OpenAI Chat 流式自动注入 `stream_options.include_usage = true`（遇 400 自动回退）。
    #[serde(default = "default_true")]
    pub inject_openai_stream_usage: bool,
    /// 全局默认熔断模式（开箱默认 Warn，绝不误杀首次接入业务）。
    #[serde(default)]
    pub guard_mode: GuardMode,
    /// 单会话消费上限规则模式（未单独覆盖时沿用 guard_mode）。
    #[serde(default)]
    pub session_cap_mode: Option<GuardMode>,
    /// 单会话金额上限（美元）。
    #[serde(default = "default_session_cap")]
    pub session_cap_usd: Option<f64>,
    /// 单日非 CI 消费上限规则模式。
    #[serde(default)]
    pub daily_cap_mode: Option<GuardMode>,
    /// 单日非 CI 消费上限（美元）。
    #[serde(default = "default_daily_cap")]
    pub daily_cap_usd: Option<f64>,
    /// 重复工具调用死循环侦测模式。
    #[serde(default)]
    pub loop_guard_mode: Option<GuardMode>,
    /// 连续多少轮相同工具指纹触发死循环判定（默认 5）。
    #[serde(default = "default_loop_threshold")]
    pub loop_threshold: u32,
    /// 持续失血告警阈值（连续 N 轮可避免全额 Miss 且上下文膨胀，仅告警永不拦截）。
    #[serde(default = "default_bleed_threshold")]
    pub continuous_bleed_threshold: u32,
}

fn default_true() -> bool {
    true
}
fn default_session_cap() -> Option<f64> {
    Some(5.0)
}
fn default_daily_cap() -> Option<f64> {
    Some(25.0)
}
fn default_loop_threshold() -> u32 {
    5
}
fn default_bleed_threshold() -> u32 {
    4
}

impl Default for GuardrailConfig {
    fn default() -> Self {
        Self {
            stabilize_tools_order: false,
            stabilize_schema_keys: false,
            auto_breakpoints: false,
            auto_breakpoints_dry_run: true,
            inject_openai_stream_usage: true,
            guard_mode: GuardMode::Warn,
            session_cap_mode: None,
            session_cap_usd: default_session_cap(),
            daily_cap_mode: None,
            daily_cap_usd: default_daily_cap(),
            loop_guard_mode: None,
            loop_threshold: default_loop_threshold(),
            continuous_bleed_threshold: default_bleed_threshold(),
        }
    }
}

impl GuardrailConfig {
    pub fn effective_session_cap_mode(&self) -> GuardMode {
        self.session_cap_mode.unwrap_or(self.guard_mode)
    }
    pub fn effective_daily_cap_mode(&self) -> GuardMode {
        self.daily_cap_mode.unwrap_or(self.guard_mode)
    }
    pub fn effective_loop_mode(&self) -> GuardMode {
        self.loop_guard_mode.unwrap_or(self.guard_mode)
    }
}

/// 顶部菜单栏数字展示偏好。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TrayDisplayMetric {
    #[default]
    TodayCost,
    HitRate,
}

/// Neji 完整本地配置。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NejiConfig {
    #[serde(default = "default_listen_port")]
    pub listen_port: u16,
    #[serde(default = "default_anthropic_upstream")]
    pub default_anthropic_upstream: String,
    #[serde(default = "default_openai_upstream")]
    pub default_openai_upstream: String,
    #[serde(default)]
    pub profiles: BTreeMap<String, UpstreamProfile>,
    #[serde(default)]
    pub guardrails: GuardrailConfig,
    /// 数据保留天数（默认 14 天）。
    #[serde(default = "default_retention_days")]
    pub retention_days: u32,
    /// 数据库体积上限（MB，默认 500）。
    #[serde(default = "default_max_db_mb")]
    pub max_db_mb: u32,
    /// 纯内存隐私模式（不向磁盘写任何请求或响应正文）。
    #[serde(default)]
    pub ephemeral_mode: bool,
    /// 导入用于被动解析 Server 名称的 `.mcp.json` 路径列表。
    #[serde(default)]
    pub mcp_config_paths: Vec<String>,
    /// 界面语言偏好（默认英文，支持 zh-CN）。
    #[serde(default = "default_locale")]
    pub locale: String,
    /// 菜单栏展示指标偏好。
    #[serde(default)]
    pub tray_metric: TrayDisplayMetric,
}

fn default_listen_port() -> u16 {
    4318
}
fn default_anthropic_upstream() -> String {
    "https://api.anthropic.com".to_string()
}
fn default_openai_upstream() -> String {
    "https://api.openai.com".to_string()
}
fn default_retention_days() -> u32 {
    14
}
fn default_max_db_mb() -> u32 {
    500
}
fn default_locale() -> String {
    "en".to_string()
}

impl Default for NejiConfig {
    fn default() -> Self {
        let mut profiles = BTreeMap::new();
        profiles.insert(
            "openrouter".to_string(),
            UpstreamProfile {
                upstream_base_url: "https://openrouter.ai/api".to_string(),
                wire_protocol: WireProtocol::OpenaiChat,
                cache_dialect: CacheDialect::Generic,
            },
        );
        Self {
            listen_port: default_listen_port(),
            default_anthropic_upstream: default_anthropic_upstream(),
            default_openai_upstream: default_openai_upstream(),
            profiles,
            guardrails: GuardrailConfig::default(),
            retention_days: default_retention_days(),
            max_db_mb: default_max_db_mb(),
            ephemeral_mode: false,
            mcp_config_paths: Vec::new(),
            locale: default_locale(),
            tray_metric: TrayDisplayMetric::default(),
        }
    }
}

/// 返回 macOS / 跨平台默认共享数据目录（桌面 App 与 `neji start` 默认互通）。
pub fn default_data_dir() -> PathBuf {
    if let Ok(custom) = std::env::var("NEJI_DATA_DIR") {
        if !custom.trim().is_empty() {
            return PathBuf::from(custom);
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(home) = dirs::home_dir() {
            return home
                .join("Library")
                .join("Application Support")
                .join("cloud.zmzai.neji");
        }
    }
    dirs::data_local_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("neji")
}

pub fn default_db_path(data_dir: &Path) -> PathBuf {
    data_dir.join("data.db")
}

pub fn default_config_path(data_dir: &Path) -> PathBuf {
    data_dir.join("config.json")
}

pub fn default_runtime_path(data_dir: &Path) -> PathBuf {
    data_dir.join("runtime.json")
}

impl NejiConfig {
    /// 从磁盘加载配置，不存在时返回开箱默认配置。
    pub fn load_or_default(path: &Path) -> Self {
        match std::fs::read_to_string(path) {
            Ok(raw) => serde_json::from_str(&raw).unwrap_or_default(),
            Err(_) => Self::default(),
        }
    }

    /// 原子保存配置文件。
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let body = serde_json::to_string_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, body)?;
        std::fs::rename(tmp, path)?;
        Ok(())
    }
}
