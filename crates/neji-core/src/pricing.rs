//! 模型单价表、日期后缀规范化、Unpriced 优雅降级与四口径费用核算。

use crate::types::{CacheStatus, CostBreakdown, TokenUsage, WireProtocol};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// 单个模型的百万 Token 单价定义（美元 / 1M tokens）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ModelPrice {
    pub model_pattern: String,
    pub input_per_mtok: f64,
    pub output_per_mtok: f64,
    /// 缓存读取单价（Anthropic 0.1x；OpenAI 通常 0.1x–0.5x）。
    pub cache_read_per_mtok: f64,
    /// 5 分钟 TTL 缓存写入单价（Anthropic 1.25x；OpenAI 为 1.0x 即等于基础输入价）。
    pub cache_write_5m_per_mtok: f64,
    /// 1 小时 TTL 缓存写入单价（Anthropic 2.0x）。
    pub cache_write_1h_per_mtok: f64,
    /// 供应商触发 Prompt Caching 的最低输入 token 门槛。
    pub min_cacheable_tokens: u64,
    /// 默认 TTL 秒数（用于判定 TTL 自然过期）。
    pub default_ttl_secs: u64,
}

/// 价格目录（内置官方模型表 + 用户本地自定义覆盖表）。
#[derive(Debug, Clone)]
pub struct PricingCatalog {
    builtin: Vec<ModelPrice>,
    overrides: BTreeMap<String, ModelPrice>,
}

impl Default for PricingCatalog {
    fn default() -> Self {
        Self::new(BTreeMap::new())
    }
}

impl PricingCatalog {
    pub fn new(overrides: BTreeMap<String, ModelPrice>) -> Self {
        Self {
            builtin: builtin_prices(),
            overrides,
        }
    }

    pub fn set_override(&mut self, model: String, price: ModelPrice) {
        self.overrides.insert(normalize_model_id(&model), price);
    }

    pub fn overrides(&self) -> &BTreeMap<String, ModelPrice> {
        &self.overrides
    }

    pub fn all_known_prices(&self) -> Vec<ModelPrice> {
        let mut merged: BTreeMap<String, ModelPrice> = BTreeMap::new();
        for p in &self.builtin {
            merged.insert(p.model_pattern.clone(), p.clone());
        }
        for (k, v) in &self.overrides {
            merged.insert(k.clone(), v.clone());
        }
        merged.into_values().collect()
    }

    /// 查找模型单价；未收录模型返回 `None`（绝不编造估算价）。
    pub fn lookup(&self, raw_model: &str) -> Option<ModelPrice> {
        let normalized = normalize_model_id(raw_model);

        // 1. 优先精确匹配用户自定义覆盖表
        if let Some(p) = self.overrides.get(&normalized) {
            return Some(p.clone());
        }
        // 尝试去掉厂商前缀（如 `anthropic/claude-sonnet-4-5` -> `claude-sonnet-4-5`）
        let stripped = strip_vendor_prefix(&normalized);
        if let Some(p) = self.overrides.get(stripped) {
            return Some(p.clone());
        }

        // 2. 匹配内置表：先精确，再最长前缀匹配（自动覆盖带日期后缀模型如 -20250929）
        for candidate in [normalized.as_str(), stripped] {
            if let Some(exact) = self.builtin.iter().find(|p| p.model_pattern == candidate) {
                return Some(exact.clone());
            }
        }

        let mut best: Option<&ModelPrice> = None;
        for p in &self.builtin {
            if stripped.starts_with(&p.model_pattern) || normalized.starts_with(&p.model_pattern) {
                match best {
                    None => best = Some(p),
                    Some(prev) if p.model_pattern.len() > prev.model_pattern.len() => {
                        best = Some(p)
                    }
                    _ => {}
                }
            }
        }
        best.cloned()
    }

    /// 获取该模型/协议的缓存最低 token 门槛（即使模型未定价也提供合理协议默认门槛供诊断用）。
    pub fn min_cacheable_tokens(&self, raw_model: &str, protocol: WireProtocol) -> u64 {
        if let Some(price) = self.lookup(raw_model) {
            return price.min_cacheable_tokens;
        }
        let lower = raw_model.to_ascii_lowercase();
        match protocol {
            WireProtocol::Anthropic => {
                if lower.contains("haiku") {
                    2048
                } else {
                    1024
                }
            }
            WireProtocol::OpenaiChat | WireProtocol::OpenaiResponses => 1024,
        }
    }

    /// 获取默认缓存 TTL 秒数（默认 5 分钟 = 300s）。
    pub fn default_ttl_secs(&self, raw_model: &str) -> u64 {
        self.lookup(raw_model)
            .map(|p| p.default_ttl_secs)
            .unwrap_or(300)
    }

    /// 核算四口径费用 + Dry-Run 模拟省钱；若模型未定价，全部返回 None 并标记 unpriced=true。
    pub fn calculate_cost(
        &self,
        raw_model: &str,
        usage: &TokenUsage,
        sent_status: CacheStatus,
        raw_status: CacheStatus,
        expected_cacheable_prefix_tokens: u64,
        dry_run_breakpoint_tokens: u64,
    ) -> CostBreakdown {
        let Some(price) = self.lookup(raw_model) else {
            return CostBreakdown {
                unpriced: true,
                actual_cost_usd: None,
                saved_by_cache_usd: None,
                wasted_miss_usd: None,
                prevented_waste_usd: None,
                simulated_savings_usd: None,
            };
        };

        let m = 1_000_000.0;
        let actual_cost = (usage.uncached_input_tokens as f64 * price.input_per_mtok
            + usage.cache_write_5m_tokens as f64 * price.cache_write_5m_per_mtok
            + usage.cache_write_1h_tokens as f64 * price.cache_write_1h_per_mtok
            + usage.cache_read_tokens as f64 * price.cache_read_per_mtok
            + usage.output_tokens as f64 * price.output_per_mtok)
            / m;

        let saved_by_cache = (usage.cache_read_tokens as f64
            * (price.input_per_mtok - price.cache_read_per_mtok).max(0.0))
            / m;

        // 保守下界浪费估算：仅对可避免代码/配置类 Miss 计算
        let wasted_miss = if sent_status.is_avoidable_miss() {
            let missed_tokens =
                expected_cacheable_prefix_tokens.saturating_sub(usage.cache_read_tokens);
            // 若发生重复 cache write，则浪费差额为 write 单价 - read 单价；否则为普通输入单价 - read 单价
            let effective_miss_unit = if usage.cache_write_1h_tokens > 0 && missed_tokens > 0 {
                price.cache_write_1h_per_mtok
            } else if usage.cache_write_5m_tokens > 0 && missed_tokens > 0 {
                price.cache_write_5m_per_mtok
            } else {
                price.input_per_mtok
            };
            (missed_tokens as f64 * (effective_miss_unit - price.cache_read_per_mtok).max(0.0)) / m
        } else {
            0.0
        };

        // 双轨护栏兜住省下金额：入站 raw 原本会可避免 Miss，但出站 sent 成功命中缓存
        let prevented_waste = if raw_status.is_avoidable_miss()
            && !sent_status.is_avoidable_miss()
            && usage.cache_read_tokens > 0
        {
            let protected = usage
                .cache_read_tokens
                .min(expected_cacheable_prefix_tokens.max(usage.cache_read_tokens));
            (protected as f64 * (price.input_per_mtok - price.cache_read_per_mtok).max(0.0)) / m
        } else {
            0.0
        };

        // Dry-Run 自动断点模拟省钱（独立字段，绝不混入实际账本）
        let simulated_savings = if dry_run_breakpoint_tokens >= price.min_cacheable_tokens
            && usage.cache_read_tokens == 0
        {
            Some(
                (dry_run_breakpoint_tokens as f64
                    * (price.input_per_mtok - price.cache_read_per_mtok).max(0.0))
                    / m,
            )
        } else {
            None
        };

        CostBreakdown {
            unpriced: false,
            actual_cost_usd: Some(round6(actual_cost)),
            saved_by_cache_usd: Some(round6(saved_by_cache)),
            wasted_miss_usd: Some(round6(wasted_miss)),
            prevented_waste_usd: Some(round6(prevented_waste)),
            simulated_savings_usd: simulated_savings.map(round6),
        }
    }
}

fn round6(v: f64) -> f64 {
    (v * 1_000_000.0).round() / 1_000_000.0
}

pub fn normalize_model_id(raw: &str) -> String {
    raw.trim().to_ascii_lowercase()
}

fn strip_vendor_prefix(model: &str) -> &str {
    model
        .rsplit_once('/')
        .map(|(_, tail)| tail)
        .unwrap_or(model)
}

fn anthropic_price(pattern: &str, input: f64, output: f64, min_cacheable: u64) -> ModelPrice {
    ModelPrice {
        model_pattern: pattern.to_string(),
        input_per_mtok: round6(input),
        output_per_mtok: round6(output),
        cache_read_per_mtok: round6(input * 0.1),
        cache_write_5m_per_mtok: round6(input * 1.25),
        cache_write_1h_per_mtok: round6(input * 2.0),
        min_cacheable_tokens: min_cacheable,
        default_ttl_secs: 300,
    }
}

fn openai_price(pattern: &str, input: f64, output: f64, cached_read: f64) -> ModelPrice {
    ModelPrice {
        model_pattern: pattern.to_string(),
        input_per_mtok: input,
        output_per_mtok: output,
        cache_read_per_mtok: cached_read,
        cache_write_5m_per_mtok: input,
        cache_write_1h_per_mtok: input,
        min_cacheable_tokens: 1024,
        default_ttl_secs: 300,
    }
}

/// 内置主流 Anthropic / OpenAI 模型参考单价表（可随时通过本地自定义价格覆盖）。
fn builtin_prices() -> Vec<ModelPrice> {
    vec![
        // Anthropic Claude 4 / 4.5 / 4.6 系列
        anthropic_price("claude-opus-4-6", 5.0, 25.0, 1024),
        anthropic_price("claude-opus-4-5", 5.0, 25.0, 1024),
        anthropic_price("claude-opus-4-1", 15.0, 75.0, 1024),
        anthropic_price("claude-opus-4", 15.0, 75.0, 1024),
        anthropic_price("claude-sonnet-4-6", 3.0, 15.0, 1024),
        anthropic_price("claude-sonnet-4-5", 3.0, 15.0, 1024),
        anthropic_price("claude-sonnet-4", 3.0, 15.0, 1024),
        anthropic_price("claude-haiku-4-5", 1.0, 5.0, 2048),
        anthropic_price("claude-3-7-sonnet", 3.0, 15.0, 1024),
        anthropic_price("claude-3-5-sonnet", 3.0, 15.0, 1024),
        anthropic_price("claude-3-5-haiku", 0.8, 4.0, 2048),
        // OpenAI GPT-5 / 4.1 / 4o / o-series
        openai_price("gpt-5.4", 2.5, 15.0, 0.25),
        openai_price("gpt-5.2", 1.75, 14.0, 0.175),
        openai_price("gpt-5-mini", 0.25, 2.0, 0.025),
        openai_price("gpt-5-nano", 0.05, 0.4, 0.005),
        openai_price("gpt-5", 1.25, 10.0, 0.125),
        openai_price("gpt-4.1-mini", 0.4, 1.6, 0.1),
        openai_price("gpt-4.1-nano", 0.1, 0.4, 0.025),
        openai_price("gpt-4.1", 2.0, 8.0, 0.5),
        openai_price("gpt-4o-mini", 0.15, 0.6, 0.075),
        openai_price("gpt-4o", 2.5, 10.0, 1.25),
        openai_price("o4-mini", 1.1, 4.4, 0.275),
        openai_price("o3-mini", 1.1, 4.4, 0.55),
        openai_price("o3", 2.0, 8.0, 0.5),
        // DeepSeek / Kimi / GLM 等常见 OpenAI 兼容与中转站主力模型（参考公开美元单价，可随时自定义覆盖）
        openai_price("deepseek-chat", 0.27, 1.10, 0.07),
        openai_price("deepseek-reasoner", 0.55, 2.19, 0.14),
        openai_price("deepseek-v3", 0.27, 1.10, 0.07),
        openai_price("deepseek-r1", 0.55, 2.19, 0.14),
        openai_price("kimi-k2", 0.60, 2.50, 0.15),
        openai_price("glm-4.5", 0.60, 2.20, 0.11),
        openai_price("glm-4", 0.50, 1.50, 0.10),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_dated_and_vendor_prefixed_models() {
        let catalog = PricingCatalog::default();
        let sonnet = catalog
            .lookup("claude-sonnet-4-5-20250929")
            .expect("应匹配带日期后缀的 claude-sonnet-4-5");
        assert_eq!(sonnet.input_per_mtok, 3.0);
        assert_eq!(sonnet.cache_read_per_mtok, 0.3);

        let openrouter = catalog
            .lookup("anthropic/claude-opus-4-5")
            .expect("应剥离厂商前缀后匹配");
        assert_eq!(openrouter.input_per_mtok, 5.0);
    }

    #[test]
    fn unknown_model_gracefully_returns_unpriced() {
        let catalog = PricingCatalog::default();
        assert!(catalog.lookup("ft:my-private-model-v9").is_none());

        let cost = catalog.calculate_cost(
            "ft:my-private-model-v9",
            &TokenUsage {
                uncached_input_tokens: 10_000,
                output_tokens: 500,
                ..Default::default()
            },
            CacheStatus::MissDynamicToken,
            CacheStatus::MissDynamicToken,
            10_000,
            0,
        );
        assert!(cost.unpriced);
        assert!(cost.actual_cost_usd.is_none());
        assert!(cost.wasted_miss_usd.is_none());
    }

    #[test]
    fn custom_override_takes_precedence() {
        let mut catalog = PricingCatalog::default();
        catalog.set_override(
            "my-relay-model".into(),
            openai_price("my-relay-model", 1.0, 2.0, 0.1),
        );
        let found = catalog.lookup("my-relay-model").expect("自定义单价应生效");
        assert_eq!(found.input_per_mtok, 1.0);
    }

    #[test]
    fn computes_four_bucket_costs_accurately() {
        let catalog = PricingCatalog::default();
        // 模拟 100k token 在 claude-sonnet-4-5 上因时间戳打穿缓存导致重新 5m cache_write
        let miss_cost = catalog.calculate_cost(
            "claude-sonnet-4-5",
            &TokenUsage {
                uncached_input_tokens: 500,
                cache_write_5m_tokens: 100_000,
                cache_write_1h_tokens: 0,
                cache_read_tokens: 0,
                output_tokens: 200,
            },
            CacheStatus::MissDynamicToken,
            CacheStatus::MissDynamicToken,
            100_000,
            0,
        );
        // 写缓存 $0.375 + 未缓存 $0.0015 + 输出 $0.003 = $0.3795
        assert!((miss_cost.actual_cost_usd.unwrap() - 0.3795).abs() < 1e-6);
        // 浪费 = 100k * ($3.75 - $0.30) / 1M = $0.345
        assert!((miss_cost.wasted_miss_usd.unwrap() - 0.345).abs() < 1e-6);

        // 模拟开启护栏兜住后下一轮命中缓存
        let saved_cost = catalog.calculate_cost(
            "claude-sonnet-4-5",
            &TokenUsage {
                uncached_input_tokens: 500,
                cache_read_tokens: 100_000,
                output_tokens: 200,
                ..Default::default()
            },
            CacheStatus::Hit,
            CacheStatus::MissKeyOrToolOrder,
            100_000,
            0,
        );
        // 读缓存 $0.03 + 未缓存 $0.0015 + 输出 $0.003 = $0.0345
        assert!((saved_cost.actual_cost_usd.unwrap() - 0.0345).abs() < 1e-6);
        assert!((saved_cost.saved_by_cache_usd.unwrap() - 0.27).abs() < 1e-6);
        assert!((saved_cost.prevented_waste_usd.unwrap() - 0.27).abs() < 1e-6);
        assert_eq!(saved_cost.wasted_miss_usd.unwrap(), 0.0);
    }
}
