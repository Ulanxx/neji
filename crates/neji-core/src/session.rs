//! 双轨会话归簇引擎（显式头/previous_response_id + 30 分钟活跃池隐式前缀自动续链）。

use crate::protocol::ParsedRequest;
use crate::types::{SectionRef, WireProtocol};
use chrono::{DateTime, Duration, Utc};
use parking_lot::RwLock;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use uuid::Uuid;

/// 内存态会话追踪快照（支持高速前缀匹配与 Responses 链式回溯）。
#[derive(Debug, Clone)]
pub struct ActiveSessionEntry {
    pub session_id: String,
    pub last_turn_id: String,
    pub last_turn_index: u32,
    pub last_updated: DateTime<Utc>,
    pub protocol: WireProtocol,
    pub profile: String,
    pub model: String,
    pub explicit_key: Option<String>,
    pub last_response_id: Option<String>,
    /// 本会话最近一轮发往上游的逻辑段哈希（用于隐式续链）。
    pub last_sent_refs: Vec<SectionRef>,
    /// 用于在 tools/system 发生微变时仍能通过消息历史续接同一会话。
    pub message_hashes: Vec<String>,
    pub system_hashes: Vec<String>,
}

/// 跨会话短周期共享前缀观察记录（仅内存态不可逆 Auth 8 字节短摘要，不保存任何 Key）。
#[derive(Debug, Clone)]
struct CrossSessionToolsSystem {
    raw_hash: String,
    canonical_hash: String,
    observed_at: DateTime<Utc>,
}

/// 会话归簇判定结果。
#[derive(Debug, Clone)]
pub struct SessionMatch {
    pub session_id: String,
    pub parent_turn_id: Option<String>,
    pub turn_index: u32,
    pub is_new_session: bool,
    pub prev_turn_at: Option<DateTime<Utc>>,
    pub cross_session_drift_hint: Option<String>,
}

#[derive(Default)]
pub struct SessionTracker {
    sessions: RwLock<HashMap<String, ActiveSessionEntry>>,
    explicit_index: RwLock<HashMap<String, String>>,
    response_id_index: RwLock<HashMap<String, String>>,
    cross_session_prefix: RwLock<HashMap<String, CrossSessionToolsSystem>>,
}

impl SessionTracker {
    /// 按双轨策略归簇当前请求到已有会话或新建会话。
    pub fn resolve(
        &self,
        parsed: &ParsedRequest,
        profile: &str,
        sent_refs: &[SectionRef],
        auth_fingerprint: Option<&str>,
    ) -> SessionMatch {
        let now = Utc::now();
        let cutoff = now - Duration::minutes(30);

        // 1. 显式轨道 A：OpenAI Responses `previous_response_id` 精确续链
        if let Some(prev_resp_id) = &parsed.previous_response_id {
            if let Some(sid) = self.response_id_index.read().get(prev_resp_id).cloned() {
                if let Some(entry) = self.sessions.read().get(&sid).cloned() {
                    return SessionMatch {
                        session_id: entry.session_id,
                        parent_turn_id: Some(entry.last_turn_id),
                        turn_index: entry.last_turn_index + 1,
                        is_new_session: false,
                        prev_turn_at: Some(entry.last_updated),
                        cross_session_drift_hint: None,
                    };
                }
            }
        }

        // 2. 显式轨道 B：`x-neji-session` 请求头或 `prompt_cache_key`
        let explicit_key = parsed
            .explicit_session_id
            .as_ref()
            .map(|s| format!("hdr:{profile}:{s}"))
            .or_else(|| {
                parsed
                    .prompt_cache_key
                    .as_ref()
                    .map(|k| format!("pck:{profile}:{}:{k}", parsed.model))
            });

        if let Some(ek) = &explicit_key {
            if let Some(sid) = self.explicit_index.read().get(ek).cloned() {
                if let Some(entry) = self.sessions.read().get(&sid).cloned() {
                    return SessionMatch {
                        session_id: entry.session_id,
                        parent_turn_id: Some(entry.last_turn_id),
                        turn_index: entry.last_turn_index + 1,
                        is_new_session: false,
                        prev_turn_at: Some(entry.last_updated),
                        cross_session_drift_hint: None,
                    };
                }
            }
            // 请求显式携带了全新的 x-neji-session / prompt_cache_key：必须开启独立新会话，绝不回落并入其他会话
            let cross_hint = auth_fingerprint
                .and_then(|afp| self.check_cross_session_drift(parsed, profile, afp, now));
            return SessionMatch {
                session_id: format!("sess_{}", &Uuid::new_v4().simple().to_string()[..12]),
                parent_turn_id: None,
                turn_index: 1,
                is_new_session: true,
                prev_turn_at: None,
                cross_session_drift_hint: cross_hint,
            };
        }

        // 3. 零配置隐式轨道：比对 30 分钟内活跃同 (protocol, profile, model) 会话的消息历史前缀
        let cur_msgs: Vec<&str> = sent_refs
            .iter()
            .filter(|r| r.section == "messages" || r.section == "input")
            .map(|r| r.blob_hash.as_str())
            .collect();
        let cur_sys: Vec<&str> = sent_refs
            .iter()
            .filter(|r| r.section == "system" || r.section == "instructions")
            .map(|r| r.blob_hash.as_str())
            .collect();

        let mut best: Option<(usize, ActiveSessionEntry)> = None;
        for entry in self.sessions.read().values() {
            if entry.last_updated < cutoff
                || entry.protocol != parsed.protocol
                || entry.profile != profile
                || entry.model != parsed.model
            {
                continue;
            }
            if entry.message_hashes.is_empty() || cur_msgs.is_empty() {
                continue;
            }
            // 新轮次通常比上一轮多出 assistant + user 消息，因此允许 cur_msgs.len() >= entry.message_hashes.len()
            // 且只要前序历史（尤其是首条 user 消息）高度一致，即使 tools/system 微变导致 Cache Miss 也准确续接！
            let shared_msg_prefix = entry
                .message_hashes
                .iter()
                .zip(cur_msgs.iter())
                .take_while(|(a, b)| a.as_str() == **b)
                .count();

            // 兼容历史被修改/截断场景：即便首条消息后面变了，只要首条消息一致且系统段高度重合也可归入
            let first_msg_same = entry
                .message_hashes
                .first()
                .zip(cur_msgs.first())
                .is_some_and(|(a, b)| a.as_str() == *b);

            if shared_msg_prefix == 0 && !first_msg_same {
                continue;
            }

            let shared_sys = entry
                .system_hashes
                .iter()
                .zip(cur_sys.iter())
                .take_while(|(a, b)| a.as_str() == **b)
                .count();

            let grow_bonus = if cur_msgs.len() >= entry.message_hashes.len() {
                100
            } else {
                0
            };
            let score = shared_msg_prefix * 1000 + shared_sys * 10 + grow_bonus;

            if score > 0 {
                match &best {
                    None => best = Some((score, entry.clone())),
                    Some((prev_score, prev_entry))
                        if score > *prev_score
                            || (score == *prev_score
                                && entry.last_updated > prev_entry.last_updated) =>
                    {
                        best = Some((score, entry.clone()))
                    }
                    _ => {}
                }
            }
        }

        if let Some((_, entry)) = best {
            return SessionMatch {
                session_id: entry.session_id,
                parent_turn_id: Some(entry.last_turn_id),
                turn_index: entry.last_turn_index + 1,
                is_new_session: false,
                prev_turn_at: Some(entry.last_updated),
                cross_session_drift_hint: None,
            };
        }

        // 4. 全新会话：检查跨会话 5 分钟内同 Auth 摘要是否出现 tools+system 仅排序抖动（弱提示，绝不标红柱）
        let cross_hint = auth_fingerprint
            .and_then(|afp| self.check_cross_session_drift(parsed, profile, afp, now));

        SessionMatch {
            session_id: format!("sess_{}", &Uuid::new_v4().simple().to_string()[..12]),
            parent_turn_id: None,
            turn_index: 1,
            is_new_session: true,
            prev_turn_at: None,
            cross_session_drift_hint: cross_hint,
        }
    }

    /// 轮次完成后更新内存会话索引与 `previous_response_id` 映射。
    #[allow(clippy::too_many_arguments)]
    pub fn record_completion(
        &self,
        session_id: &str,
        turn_id: &str,
        turn_index: u32,
        parsed: &ParsedRequest,
        profile: &str,
        sent_refs: Vec<SectionRef>,
        response_id: Option<String>,
        auth_fingerprint: Option<&str>,
    ) {
        let now = Utc::now();
        let explicit_key = parsed
            .explicit_session_id
            .as_ref()
            .map(|s| format!("hdr:{profile}:{s}"))
            .or_else(|| {
                parsed
                    .prompt_cache_key
                    .as_ref()
                    .map(|k| format!("pck:{profile}:{}:{k}", parsed.model))
            });

        let message_hashes: Vec<String> = sent_refs
            .iter()
            .filter(|r| r.section == "messages" || r.section == "input")
            .map(|r| r.blob_hash.clone())
            .collect();
        let system_hashes: Vec<String> = sent_refs
            .iter()
            .filter(|r| r.section == "system" || r.section == "instructions")
            .map(|r| r.blob_hash.clone())
            .collect();

        if let Some(ek) = &explicit_key {
            self.explicit_index
                .write()
                .insert(ek.clone(), session_id.to_string());
        }
        if let Some(rid) = &response_id {
            self.response_id_index
                .write()
                .insert(rid.clone(), session_id.to_string());
        }
        if let Some(afp) = auth_fingerprint {
            self.update_cross_session_prefix(parsed, profile, afp, now);
        }

        self.sessions.write().insert(
            session_id.to_string(),
            ActiveSessionEntry {
                session_id: session_id.to_string(),
                last_turn_id: turn_id.to_string(),
                last_turn_index: turn_index,
                last_updated: now,
                protocol: parsed.protocol,
                profile: profile.to_string(),
                model: parsed.model.clone(),
                explicit_key,
                last_response_id: response_id,
                last_sent_refs: sent_refs,
                message_hashes,
                system_hashes,
            },
        );
    }

    pub fn clear(&self) {
        self.sessions.write().clear();
        self.explicit_index.write().clear();
        self.response_id_index.write().clear();
        self.cross_session_prefix.write().clear();
    }

    fn check_cross_session_drift(
        &self,
        parsed: &ParsedRequest,
        profile: &str,
        auth_fp: &str,
        now: DateTime<Utc>,
    ) -> Option<String> {
        let key = format!(
            "{}:{}:{}:{}",
            parsed.protocol.as_str(),
            profile,
            parsed.model,
            auth_fp
        );
        let (raw_h, canon_h) = compute_tools_system_hashes(parsed)?;
        let guard = self.cross_session_prefix.read();
        let prev = guard.get(&key)?;
        if now - prev.observed_at <= Duration::minutes(5)
            && prev.raw_hash != raw_h
            && prev.canonical_hash == canon_h
        {
            Some(
                "Cross-session note: tools/system have identical semantics to another recent session on this key, but serialized in a different key/tool order.".to_string(),
            )
        } else {
            None
        }
    }

    fn update_cross_session_prefix(
        &self,
        parsed: &ParsedRequest,
        profile: &str,
        auth_fp: &str,
        now: DateTime<Utc>,
    ) {
        let key = format!(
            "{}:{}:{}:{}",
            parsed.protocol.as_str(),
            profile,
            parsed.model,
            auth_fp
        );
        if let Some((raw_h, canon_h)) = compute_tools_system_hashes(parsed) {
            self.cross_session_prefix.write().insert(
                key,
                CrossSessionToolsSystem {
                    raw_hash: raw_h,
                    canonical_hash: canon_h,
                    observed_at: now,
                },
            );
        }
    }
}

/// 生成不可逆 8 字节内存态 Auth 短摘要（绝不存储原 Key）。
pub fn ephemeral_auth_fingerprint(auth_header: Option<&str>) -> Option<String> {
    let raw = auth_header?.trim();
    if raw.is_empty() {
        return None;
    }
    let mut h = Sha256::new();
    h.update(b"neji-ephemeral-salt::");
    h.update(raw.as_bytes());
    let digest = hex::encode(h.finalize());
    Some(digest[..16].to_string())
}

fn compute_tools_system_hashes(parsed: &ParsedRequest) -> Option<(String, String)> {
    let mut raw_h = Sha256::new();
    let mut canon_items = Vec::new();
    let mut count = 0usize;
    for s in &parsed.sections {
        if s.section == "tools" || s.section == "system" || s.section == "instructions" {
            raw_h.update(s.section.as_bytes());
            raw_h.update(s.raw_text.as_bytes());
            canon_items.push(format!("{}:{}", s.section, s.canonical_text));
            count += 1;
        }
    }
    if count == 0 {
        return None;
    }
    canon_items.sort();
    let mut canon_h = Sha256::new();
    for item in canon_items {
        canon_h.update(item.as_bytes());
    }
    Some((
        hex::encode(raw_h.finalize()),
        hex::encode(canon_h.finalize()),
    ))
}
