//! 本地存储引擎：支持 SQLite (WAL + SHA-256 内容寻址 flate2 压缩 Blob) 与纯内存 Ephemeral 模式。

use crate::pricing::ModelPrice;
use crate::types::{
    CacheStatus, McpServerAudit, SessionSource, SessionSummary, TodaySummary, ToolAuditItem,
    TrayHealth, TurnRecord, WireProtocol,
};
use chrono::{DateTime, Datelike, Duration, Local, TimeZone, Utc};
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use flate2::Compression;
use parking_lot::{Mutex, RwLock};
use rusqlite::{params, Connection, OptionalExtension};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum StorageError {
    #[error("SQLite 错误: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("IO 错误: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON 序列化错误: {0}")]
    Json(#[from] serde_json::Error),
}

/// 统一存储接口，屏蔽 SQLite 持久化与纯内存 Ephemeral 隐私模式差异。
pub enum Store {
    Sqlite(SqliteStore),
    Ephemeral(EphemeralStore),
}

impl Store {
    pub fn open_sqlite(path: &Path) -> Result<Self, StorageError> {
        Ok(Store::Sqlite(SqliteStore::open(path)?))
    }

    pub fn new_ephemeral() -> Self {
        Store::Ephemeral(EphemeralStore::default())
    }

    pub fn is_ephemeral(&self) -> bool {
        matches!(self, Store::Ephemeral(_))
    }

    pub fn db_path(&self) -> Option<PathBuf> {
        match self {
            Store::Sqlite(s) => Some(s.path.clone()),
            Store::Ephemeral(_) => None,
        }
    }

    /// 按 SHA-256 去重写入压缩 Blob，返回哈希值。
    pub fn put_blob(&self, raw_bytes: &[u8]) -> Result<String, StorageError> {
        match self {
            Store::Sqlite(s) => s.put_blob(raw_bytes),
            Store::Ephemeral(e) => Ok(e.put_blob(raw_bytes)),
        }
    }

    /// 按哈希读取解压后的原始字节。
    pub fn get_blob(&self, hash: &str) -> Result<Option<Vec<u8>>, StorageError> {
        match self {
            Store::Sqlite(s) => s.get_blob(hash),
            Store::Ephemeral(e) => Ok(e.get_blob(hash)),
        }
    }

    /// 读取 UTF-8 文本 Blob。
    pub fn get_blob_text(&self, hash: &str) -> Result<Option<String>, StorageError> {
        Ok(self
            .get_blob(hash)?
            .map(|b| String::from_utf8_lossy(&b).to_string()))
    }

    /// 当前存储中去重后的 Blob 总数（用于测试与磁盘统计）。
    pub fn blob_count(&self) -> Result<u64, StorageError> {
        match self {
            Store::Sqlite(s) => s.blob_count(),
            Store::Ephemeral(e) => Ok(e.blobs.read().len() as u64),
        }
    }

    /// 写入或更新会话并追加一条完整 Turn 记录。
    pub fn record_turn(
        &self,
        turn: &TurnRecord,
        source: SessionSource,
        session_title: &str,
    ) -> Result<(), StorageError> {
        match self {
            Store::Sqlite(s) => s.record_turn(turn, source, session_title),
            Store::Ephemeral(e) => {
                e.record_turn(turn, source, session_title);
                Ok(())
            }
        }
    }

    /// 查询最近活跃会话列表。
    pub fn list_sessions(&self, limit: usize) -> Result<Vec<SessionSummary>, StorageError> {
        match self {
            Store::Sqlite(s) => s.list_sessions(limit),
            Store::Ephemeral(e) => Ok(e.list_sessions(limit)),
        }
    }

    /// 查询指定会话下的全部轮次（按 turn_index 升序）。
    pub fn get_session_turns(&self, session_id: &str) -> Result<Vec<TurnRecord>, StorageError> {
        match self {
            Store::Sqlite(s) => s.get_session_turns(session_id),
            Store::Ephemeral(e) => Ok(e.get_session_turns(session_id)),
        }
    }

    /// 查询单条 Turn。
    pub fn get_turn(&self, turn_id: &str) -> Result<Option<TurnRecord>, StorageError> {
        match self {
            Store::Sqlite(s) => s.get_turn(turn_id),
            Store::Ephemeral(e) => Ok(e.get_turn(turn_id)),
        }
    }

    /// 查询最近 N 轮（供 Popover 示波器实时柱状条展示，按时间升序返回）。
    pub fn recent_turns(&self, limit: usize) -> Result<Vec<TurnRecord>, StorageError> {
        match self {
            Store::Sqlite(s) => s.recent_turns(limit),
            Store::Ephemeral(e) => Ok(e.recent_turns(limit)),
        }
    }

    /// 计算今日（本地自然日，排除 ci_run）账单与健康摘要。
    pub fn today_summary(&self) -> Result<TodaySummary, StorageError> {
        let now_local = Local::now();
        let start_of_day = Local
            .with_ymd_and_hms(
                now_local.year_ce().1 as i32,
                chrono::Datelike::month(&now_local),
                chrono::Datelike::day(&now_local),
                0,
                0,
                0,
            )
            .single()
            .map(|dt| dt.with_timezone(&Utc))
            .unwrap_or_else(|| Utc::now() - Duration::hours(24));

        match self {
            Store::Sqlite(s) => s.summary_since(start_of_day, true),
            Store::Ephemeral(e) => Ok(e.summary_since(start_of_day, true)),
        }
    }

    /// 计算某个会话截至目前的累计实际花费（仅计算已定价轮次）。
    pub fn session_spent_usd(&self, session_id: &str) -> Result<f64, StorageError> {
        let turns = self.get_session_turns(session_id)?;
        Ok(turns
            .iter()
            .filter_map(|t| t.cost.actual_cost_usd)
            .sum::<f64>())
    }

    /// 跨会话 / 单会话 MCP Schema 膨胀体检聚合。
    pub fn mcp_audit(
        &self,
        session_id: Option<&str>,
        since_days: Option<u32>,
    ) -> Result<Vec<McpServerAudit>, StorageError> {
        let turns = if let Some(sid) = session_id {
            self.get_session_turns(sid)?
        } else {
            let cutoff = since_days.map(|d| Utc::now() - Duration::days(d as i64));
            let all = self.recent_turns(2000)?;
            match cutoff {
                Some(c) => all.into_iter().filter(|t| t.created_at >= c).collect(),
                None => all,
            }
        };
        let manual_mappings = self.list_mcp_mappings()?;
        Ok(aggregate_mcp_audit(&turns, &manual_mappings))
    }

    /// 读取全部手动工具 → MCP Server 映射表。
    pub fn list_mcp_mappings(&self) -> Result<BTreeMap<String, String>, StorageError> {
        match self {
            Store::Sqlite(s) => s.list_mcp_mappings(),
            Store::Ephemeral(e) => Ok(e.mcp_mappings.read().clone()),
        }
    }

    /// 写入一条手动工具 → MCP Server 归组映射。
    pub fn set_mcp_mapping(&self, tool_name: &str, server_group: &str) -> Result<(), StorageError> {
        match self {
            Store::Sqlite(s) => s.set_mcp_mapping(tool_name, server_group),
            Store::Ephemeral(e) => {
                e.mcp_mappings
                    .write()
                    .insert(tool_name.to_string(), server_group.to_string());
                Ok(())
            }
        }
    }

    /// 读取全部本地自定义模型单价覆盖表。
    pub fn list_custom_prices(&self) -> Result<BTreeMap<String, ModelPrice>, StorageError> {
        match self {
            Store::Sqlite(s) => s.list_custom_prices(),
            Store::Ephemeral(e) => Ok(e.custom_prices.read().clone()),
        }
    }

    /// 写入一条本地自定义模型单价覆盖。
    pub fn set_custom_price(&self, model: &str, price: &ModelPrice) -> Result<(), StorageError> {
        match self {
            Store::Sqlite(s) => s.set_custom_price(model, price),
            Store::Ephemeral(e) => {
                e.custom_prices
                    .write()
                    .insert(model.to_ascii_lowercase(), price.clone());
                Ok(())
            }
        }
    }

    /// 执行按天数与体积上限的滚动清理（包含孤立 Blob 回收）。
    pub fn prune(&self, retention_days: u32, max_db_mb: u32) -> Result<u64, StorageError> {
        match self {
            Store::Sqlite(s) => s.prune(retention_days, max_db_mb),
            Store::Ephemeral(e) => Ok(e.prune(retention_days)),
        }
    }

    /// 清空全部会话与轮次数据（保留用户自定义单价与手动 MCP 归组）。
    pub fn clear_telemetry(&self) -> Result<(), StorageError> {
        match self {
            Store::Sqlite(s) => s.clear_telemetry(),
            Store::Ephemeral(e) => {
                e.clear_telemetry();
                Ok(())
            }
        }
    }
}

/// 压缩并计算 SHA-256 摘要。
pub fn hash_and_compress(raw: &[u8]) -> Result<(String, Vec<u8>), StorageError> {
    let mut hasher = Sha256::new();
    hasher.update(raw);
    let hash = hex::encode(hasher.finalize());

    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
    encoder.write_all(raw)?;
    let compressed = encoder.finish()?;
    Ok((hash, compressed))
}

fn decompress_blob(compressed: &[u8]) -> Result<Vec<u8>, StorageError> {
    let mut decoder = ZlibDecoder::new(compressed);
    let mut out = Vec::new();
    decoder.read_to_end(&mut out)?;
    Ok(out)
}

/// SQLite 持久化存储（WAL 模式 + 内容寻址去重 Blob）。
pub struct SqliteStore {
    path: PathBuf,
    conn: Mutex<Connection>,
}

impl SqliteStore {
    pub fn open(path: &Path) -> Result<Self, StorageError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.pragma_update(None, "busy_timeout", 5000)?;
        init_schema(&conn)?;
        Ok(Self {
            path: path.to_path_buf(),
            conn: Mutex::new(conn),
        })
    }

    fn put_blob(&self, raw_bytes: &[u8]) -> Result<String, StorageError> {
        let (hash, compressed) = hash_and_compress(raw_bytes)?;
        let conn = self.conn.lock();
        let now = Utc::now().to_rfc3339();
        conn.execute(
            "INSERT OR IGNORE INTO blobs (hash, raw_len, compressed, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![hash, raw_bytes.len() as i64, compressed, now],
        )?;
        Ok(hash)
    }

    fn get_blob(&self, hash: &str) -> Result<Option<Vec<u8>>, StorageError> {
        let conn = self.conn.lock();
        let compressed: Option<Vec<u8>> = conn
            .query_row(
                "SELECT compressed FROM blobs WHERE hash = ?1",
                params![hash],
                |row| row.get(0),
            )
            .optional()?;
        match compressed {
            Some(data) => Ok(Some(decompress_blob(&data)?)),
            None => Ok(None),
        }
    }

    fn blob_count(&self) -> Result<u64, StorageError> {
        let conn = self.conn.lock();
        let count: i64 = conn.query_row("SELECT COUNT(*) FROM blobs", [], |r| r.get(0))?;
        Ok(count as u64)
    }

    fn record_turn(
        &self,
        turn: &TurnRecord,
        source: SessionSource,
        session_title: &str,
    ) -> Result<(), StorageError> {
        let payload_json = serde_json::to_string(turn)?;
        let created_at = turn.created_at.to_rfc3339();
        let conn = self.conn.lock();

        conn.execute(
            "INSERT INTO sessions (id, source, protocol, profile, model, title, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)
             ON CONFLICT(id) DO UPDATE SET
               model = excluded.model,
               updated_at = excluded.updated_at",
            params![
                turn.session_id,
                source.as_str(),
                turn.protocol.as_str(),
                turn.profile,
                turn.model,
                session_title,
                created_at,
            ],
        )?;

        conn.execute(
            "INSERT OR REPLACE INTO turns (
                id, session_id, turn_index, created_at, source, protocol, model,
                cache_status, raw_cache_status,
                total_input_tokens, cache_read_tokens, output_tokens,
                actual_cost_usd, saved_by_cache_usd, wasted_miss_usd, prevented_waste_usd,
                simulated_savings_usd, unpriced, blocked, has_warning, payload_json
            ) VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6, ?7,
                ?8, ?9,
                ?10, ?11, ?12,
                ?13, ?14, ?15, ?16,
                ?17, ?18, ?19, ?20, ?21
            )",
            params![
                turn.id,
                turn.session_id,
                turn.turn_index as i64,
                created_at,
                source.as_str(),
                turn.protocol.as_str(),
                turn.model,
                turn.cache_status.as_str(),
                turn.raw_cache_status.as_str(),
                turn.usage.total_input_tokens() as i64,
                turn.usage.cache_read_tokens as i64,
                turn.usage.output_tokens as i64,
                turn.cost.actual_cost_usd,
                turn.cost.saved_by_cache_usd,
                turn.cost.wasted_miss_usd,
                turn.cost.prevented_waste_usd,
                turn.cost.simulated_savings_usd,
                if turn.cost.unpriced { 1 } else { 0 },
                if turn.guardrail.blocked { 1 } else { 0 },
                if !turn.guardrail.warnings.is_empty() {
                    1
                } else {
                    0
                },
                payload_json,
            ],
        )?;

        Ok(())
    }

    fn list_sessions(&self, limit: usize) -> Result<Vec<SessionSummary>, StorageError> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT id, source, protocol, profile, model, title, created_at, updated_at
             FROM sessions
             ORDER BY updated_at DESC
             LIMIT ?1",
        )?;
        type SessionRow = (
            String,
            String,
            String,
            String,
            String,
            String,
            String,
            String,
        );
        let rows: Vec<SessionRow> = stmt
            .query_map(params![limit as i64], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                ))
            })?
            .collect::<Result<_, _>>()?;
        drop(stmt);

        let mut out = Vec::with_capacity(rows.len());
        for (id, source_s, proto_s, profile, model, title, created_s, updated_s) in rows {
            let turns = load_turns_for_session_locked(&conn, &id)?;
            out.push(build_session_summary(
                id,
                parse_source(&source_s),
                parse_protocol(&proto_s),
                profile,
                model,
                title,
                parse_dt(&created_s),
                parse_dt(&updated_s),
                &turns,
            ));
        }
        Ok(out)
    }

    fn get_session_turns(&self, session_id: &str) -> Result<Vec<TurnRecord>, StorageError> {
        let conn = self.conn.lock();
        load_turns_for_session_locked(&conn, session_id)
    }

    fn get_turn(&self, turn_id: &str) -> Result<Option<TurnRecord>, StorageError> {
        let conn = self.conn.lock();
        let json: Option<String> = conn
            .query_row(
                "SELECT payload_json FROM turns WHERE id = ?1",
                params![turn_id],
                |r| r.get(0),
            )
            .optional()?;
        match json {
            Some(j) => Ok(Some(serde_json::from_str(&j)?)),
            None => Ok(None),
        }
    }

    fn recent_turns(&self, limit: usize) -> Result<Vec<TurnRecord>, StorageError> {
        let conn = self.conn.lock();
        let mut stmt =
            conn.prepare("SELECT payload_json FROM turns ORDER BY created_at DESC LIMIT ?1")?;
        let mut turns: Vec<TurnRecord> = stmt
            .query_map(params![limit as i64], |r| r.get::<_, String>(0))?
            .filter_map(|res| res.ok())
            .filter_map(|j| serde_json::from_str(&j).ok())
            .collect();
        turns.reverse();
        Ok(turns)
    }

    fn summary_since(
        &self,
        since: DateTime<Utc>,
        exclude_ci: bool,
    ) -> Result<TodaySummary, StorageError> {
        let conn = self.conn.lock();
        let since_str = since.to_rfc3339();
        let sql = if exclude_ci {
            "SELECT payload_json FROM turns WHERE created_at >= ?1 AND source != 'ci_run' ORDER BY created_at ASC"
        } else {
            "SELECT payload_json FROM turns WHERE created_at >= ?1 ORDER BY created_at ASC"
        };
        let mut stmt = conn.prepare(sql)?;
        let turns: Vec<TurnRecord> = stmt
            .query_map(params![since_str], |r| r.get::<_, String>(0))?
            .filter_map(|res| res.ok())
            .filter_map(|j| serde_json::from_str(&j).ok())
            .collect();
        Ok(compute_summary(&turns))
    }

    fn list_mcp_mappings(&self) -> Result<BTreeMap<String, String>, StorageError> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare("SELECT tool_name, server_group FROM mcp_mappings")?;
        let mut map = BTreeMap::new();
        for row in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
            let (k, v) = row?;
            map.insert(k, v);
        }
        Ok(map)
    }

    fn set_mcp_mapping(&self, tool_name: &str, server_group: &str) -> Result<(), StorageError> {
        let conn = self.conn.lock();
        conn.execute(
            "INSERT OR REPLACE INTO mcp_mappings (tool_name, server_group) VALUES (?1, ?2)",
            params![tool_name, server_group],
        )?;
        Ok(())
    }

    fn list_custom_prices(&self) -> Result<BTreeMap<String, ModelPrice>, StorageError> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare("SELECT model_pattern, price_json FROM custom_prices")?;
        let mut map = BTreeMap::new();
        for row in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
            let (k, json) = row?;
            if let Ok(price) = serde_json::from_str::<ModelPrice>(&json) {
                map.insert(k, price);
            }
        }
        Ok(map)
    }

    fn set_custom_price(&self, model: &str, price: &ModelPrice) -> Result<(), StorageError> {
        let conn = self.conn.lock();
        let json = serde_json::to_string(price)?;
        conn.execute(
            "INSERT OR REPLACE INTO custom_prices (model_pattern, price_json) VALUES (?1, ?2)",
            params![model.to_ascii_lowercase(), json],
        )?;
        Ok(())
    }

    fn prune(&self, retention_days: u32, max_db_mb: u32) -> Result<u64, StorageError> {
        let cutoff = (Utc::now() - Duration::days(retention_days as i64)).to_rfc3339();
        let conn = self.conn.lock();
        let mut deleted =
            conn.execute("DELETE FROM turns WHERE created_at < ?1", params![cutoff])? as u64;
        conn.execute(
            "DELETE FROM sessions WHERE id NOT IN (SELECT DISTINCT session_id FROM turns)",
            [],
        )?;

        // 若数据库文件超过上限，按最旧会话逐批淘汰
        if let Ok(meta) = std::fs::metadata(&self.path) {
            let limit_bytes = max_db_mb as u64 * 1024 * 1024;
            if meta.len() > limit_bytes {
                let extra = conn.execute(
                    "DELETE FROM turns WHERE id IN (
                        SELECT id FROM turns ORDER BY created_at ASC LIMIT 200
                    )",
                    [],
                )? as u64;
                deleted += extra;
                conn.execute(
                    "DELETE FROM sessions WHERE id NOT IN (SELECT DISTINCT session_id FROM turns)",
                    [],
                )?;
            }
        }

        // 回收未被引用的孤立 Blob（通过解析存活 turns 引用集合精确清理）
        gc_orphan_blobs_locked(&conn)?;
        Ok(deleted)
    }

    fn clear_telemetry(&self) -> Result<(), StorageError> {
        let conn = self.conn.lock();
        conn.execute("DELETE FROM turns", [])?;
        conn.execute("DELETE FROM sessions", [])?;
        conn.execute("DELETE FROM blobs", [])?;
        Ok(())
    }
}

fn init_schema(conn: &Connection) -> Result<(), StorageError> {
    conn.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS blobs (
            hash TEXT PRIMARY KEY,
            raw_len INTEGER NOT NULL,
            compressed BLOB NOT NULL,
            created_at TEXT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS sessions (
            id TEXT PRIMARY KEY,
            source TEXT NOT NULL,
            protocol TEXT NOT NULL,
            profile TEXT NOT NULL,
            model TEXT NOT NULL,
            title TEXT NOT NULL,
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS turns (
            id TEXT PRIMARY KEY,
            session_id TEXT NOT NULL,
            turn_index INTEGER NOT NULL,
            created_at TEXT NOT NULL,
            source TEXT NOT NULL,
            protocol TEXT NOT NULL,
            model TEXT NOT NULL,
            cache_status TEXT NOT NULL,
            raw_cache_status TEXT NOT NULL,
            total_input_tokens INTEGER NOT NULL,
            cache_read_tokens INTEGER NOT NULL,
            output_tokens INTEGER NOT NULL,
            actual_cost_usd REAL,
            saved_by_cache_usd REAL,
            wasted_miss_usd REAL,
            prevented_waste_usd REAL,
            simulated_savings_usd REAL,
            unpriced INTEGER NOT NULL DEFAULT 0,
            blocked INTEGER NOT NULL DEFAULT 0,
            has_warning INTEGER NOT NULL DEFAULT 0,
            payload_json TEXT NOT NULL
        );

        CREATE INDEX IF NOT EXISTS idx_turns_session ON turns(session_id, turn_index);
        CREATE INDEX IF NOT EXISTS idx_turns_created ON turns(created_at DESC);

        CREATE TABLE IF NOT EXISTS mcp_mappings (
            tool_name TEXT PRIMARY KEY,
            server_group TEXT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS custom_prices (
            model_pattern TEXT PRIMARY KEY,
            price_json TEXT NOT NULL
        );
        ",
    )?;
    Ok(())
}

fn load_turns_for_session_locked(
    conn: &Connection,
    session_id: &str,
) -> Result<Vec<TurnRecord>, StorageError> {
    let mut stmt = conn.prepare(
        "SELECT payload_json FROM turns WHERE session_id = ?1 ORDER BY turn_index ASC, created_at ASC",
    )?;
    let turns = stmt
        .query_map(params![session_id], |r| r.get::<_, String>(0))?
        .filter_map(|res| res.ok())
        .filter_map(|j| serde_json::from_str(&j).ok())
        .collect();
    Ok(turns)
}

fn gc_orphan_blobs_locked(conn: &Connection) -> Result<(), StorageError> {
    let mut live_hashes = std::collections::HashSet::new();
    {
        let mut stmt = conn.prepare("SELECT payload_json FROM turns")?;
        for json in stmt.query_map([], |r| r.get::<_, String>(0))?.flatten() {
            if let Ok(turn) = serde_json::from_str::<TurnRecord>(&json) {
                for r in &turn.raw_refs {
                    live_hashes.insert(r.blob_hash.clone());
                }
                for r in &turn.sent_refs {
                    live_hashes.insert(r.blob_hash.clone());
                }
                if let Some(h) = &turn.response_summary.text_blob_hash {
                    live_hashes.insert(h.clone());
                }
            }
        }
    }

    let all_hashes: Vec<String> = {
        let mut stmt = conn.prepare("SELECT hash FROM blobs")?;
        let collected = stmt
            .query_map([], |r| r.get::<_, String>(0))?
            .filter_map(|r| r.ok())
            .collect();
        collected
    };
    for h in all_hashes {
        if !live_hashes.contains(&h) {
            conn.execute("DELETE FROM blobs WHERE hash = ?1", params![h])?;
        }
    }
    Ok(())
}

/// 纯内存 Ephemeral 隐私模式存储（零磁盘写入，进程退出即彻底销毁）。
#[derive(Default)]
pub struct EphemeralStore {
    blobs: RwLock<HashMap<String, Vec<u8>>>,
    sessions: RwLock<HashMap<String, EphemeralSessionMeta>>,
    turns: RwLock<Vec<(SessionSource, TurnRecord)>>,
    mcp_mappings: RwLock<BTreeMap<String, String>>,
    custom_prices: RwLock<BTreeMap<String, ModelPrice>>,
}

struct EphemeralSessionMeta {
    source: SessionSource,
    protocol: WireProtocol,
    profile: String,
    model: String,
    title: String,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

impl EphemeralStore {
    fn put_blob(&self, raw_bytes: &[u8]) -> String {
        let (hash, compressed) = hash_and_compress(raw_bytes).unwrap_or_else(|_| {
            let mut h = Sha256::new();
            h.update(raw_bytes);
            (hex::encode(h.finalize()), raw_bytes.to_vec())
        });
        self.blobs.write().entry(hash.clone()).or_insert(compressed);
        hash
    }

    fn get_blob(&self, hash: &str) -> Option<Vec<u8>> {
        let guard = self.blobs.read();
        guard.get(hash).and_then(|c| decompress_blob(c).ok())
    }

    fn record_turn(&self, turn: &TurnRecord, source: SessionSource, title: &str) {
        {
            let mut sessions = self.sessions.write();
            sessions
                .entry(turn.session_id.clone())
                .and_modify(|meta| {
                    meta.model = turn.model.clone();
                    meta.updated_at = turn.created_at;
                })
                .or_insert_with(|| EphemeralSessionMeta {
                    source,
                    protocol: turn.protocol,
                    profile: turn.profile.clone(),
                    model: turn.model.clone(),
                    title: title.to_string(),
                    created_at: turn.created_at,
                    updated_at: turn.created_at,
                });
        }
        let mut turns = self.turns.write();
        turns.retain(|(_, existing)| existing.id != turn.id);
        turns.push((source, turn.clone()));
    }

    fn list_sessions(&self, limit: usize) -> Vec<SessionSummary> {
        let sessions = self.sessions.read();
        let turns = self.turns.read();
        let mut list: Vec<SessionSummary> = sessions
            .iter()
            .map(|(id, meta)| {
                let s_turns: Vec<TurnRecord> = turns
                    .iter()
                    .filter(|(_, t)| t.session_id == *id)
                    .map(|(_, t)| t.clone())
                    .collect();
                build_session_summary(
                    id.clone(),
                    meta.source,
                    meta.protocol,
                    meta.profile.clone(),
                    meta.model.clone(),
                    meta.title.clone(),
                    meta.created_at,
                    meta.updated_at,
                    &s_turns,
                )
            })
            .collect();
        list.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        list.truncate(limit);
        list
    }

    fn get_session_turns(&self, session_id: &str) -> Vec<TurnRecord> {
        let mut out: Vec<TurnRecord> = self
            .turns
            .read()
            .iter()
            .filter(|(_, t)| t.session_id == session_id)
            .map(|(_, t)| t.clone())
            .collect();
        out.sort_by_key(|t| (t.turn_index, t.created_at));
        out
    }

    fn get_turn(&self, turn_id: &str) -> Option<TurnRecord> {
        self.turns
            .read()
            .iter()
            .find(|(_, t)| t.id == turn_id)
            .map(|(_, t)| t.clone())
    }

    fn recent_turns(&self, limit: usize) -> Vec<TurnRecord> {
        let turns = self.turns.read();
        let len = turns.len();
        let start = len.saturating_sub(limit);
        turns[start..].iter().map(|(_, t)| t.clone()).collect()
    }

    fn summary_since(&self, since: DateTime<Utc>, exclude_ci: bool) -> TodaySummary {
        let turns: Vec<TurnRecord> = self
            .turns
            .read()
            .iter()
            .filter(|(src, t)| {
                t.created_at >= since && (!exclude_ci || *src != SessionSource::CiRun)
            })
            .map(|(_, t)| t.clone())
            .collect();
        compute_summary(&turns)
    }

    fn prune(&self, retention_days: u32) -> u64 {
        let cutoff = Utc::now() - Duration::days(retention_days as i64);
        let mut turns = self.turns.write();
        let before = turns.len();
        turns.retain(|(_, t)| t.created_at >= cutoff);
        (before - turns.len()) as u64
    }

    fn clear_telemetry(&self) {
        self.turns.write().clear();
        self.sessions.write().clear();
        self.blobs.write().clear();
    }
}

#[allow(clippy::too_many_arguments)]
fn build_session_summary(
    id: String,
    source: SessionSource,
    protocol: WireProtocol,
    profile: String,
    model: String,
    title: String,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    turns: &[TurnRecord],
) -> SessionSummary {
    let mut total_input = 0u64;
    let mut total_cache_read = 0u64;
    let mut total_output = 0u64;
    let mut actual_sum = 0.0f64;
    let mut saved_sum = 0.0f64;
    let mut wasted_sum = 0.0f64;
    let mut prevented_sum = 0.0f64;
    let mut any_priced = false;
    let mut has_unpriced = false;
    let mut avoidable_miss_count = 0u32;
    let mut has_warning = false;
    let mut has_tripped = false;
    let mut last_status = CacheStatus::ColdStart;

    for t in turns {
        total_input += t.usage.total_input_tokens();
        total_cache_read += t.usage.cache_read_tokens;
        total_output += t.usage.output_tokens;
        if t.cost.unpriced {
            has_unpriced = true;
        } else {
            any_priced = true;
            actual_sum += t.cost.actual_cost_usd.unwrap_or(0.0);
            saved_sum += t.cost.saved_by_cache_usd.unwrap_or(0.0);
            wasted_sum += t.cost.wasted_miss_usd.unwrap_or(0.0);
            prevented_sum += t.cost.prevented_waste_usd.unwrap_or(0.0);
        }
        if t.cache_status.is_avoidable_miss() {
            avoidable_miss_count += 1;
        }
        if !t.guardrail.warnings.is_empty() {
            has_warning = true;
        }
        if t.guardrail.blocked || t.guardrail.tripped_rule.is_some() {
            has_tripped = true;
        }
        last_status = t.cache_status;
    }

    SessionSummary {
        id,
        source,
        protocol,
        profile,
        model,
        created_at,
        updated_at,
        turn_count: turns.len() as u32,
        total_input_tokens: total_input,
        total_cache_read_tokens: total_cache_read,
        total_output_tokens: total_output,
        total_actual_cost_usd: any_priced.then_some(round6(actual_sum)),
        total_saved_usd: any_priced.then_some(round6(saved_sum)),
        total_wasted_usd: any_priced.then_some(round6(wasted_sum)),
        total_prevented_usd: any_priced.then_some(round6(prevented_sum)),
        avoidable_miss_count,
        has_unpriced,
        has_warning,
        has_tripped,
        last_status,
        title,
    }
}

pub fn compute_summary(turns: &[TurnRecord]) -> TodaySummary {
    if turns.is_empty() {
        return TodaySummary::default();
    }
    let mut sessions = std::collections::HashSet::new();
    let mut total_input = 0u64;
    let mut total_cache_read = 0u64;
    let mut actual_cost = 0.0;
    let mut saved = 0.0;
    let mut wasted = 0.0;
    let mut prevented = 0.0;
    let mut simulated = 0.0;
    let mut avoidable_miss = 0u64;
    let mut unpriced_count = 0u64;
    let mut active_alerts = 0u64;

    for t in turns {
        sessions.insert(t.session_id.as_str());
        total_input += t.usage.total_input_tokens();
        total_cache_read += t.usage.cache_read_tokens;
        if t.cost.unpriced {
            unpriced_count += 1;
        } else {
            actual_cost += t.cost.actual_cost_usd.unwrap_or(0.0);
            saved += t.cost.saved_by_cache_usd.unwrap_or(0.0);
            wasted += t.cost.wasted_miss_usd.unwrap_or(0.0);
            prevented += t.cost.prevented_waste_usd.unwrap_or(0.0);
            simulated += t.cost.simulated_savings_usd.unwrap_or(0.0);
        }
        if t.cache_status.is_avoidable_miss() {
            avoidable_miss += 1;
        }
        if t.guardrail.blocked || !t.guardrail.warnings.is_empty() {
            active_alerts += 1;
        }
    }

    let last = turns.last().unwrap();
    let health = if last.guardrail.blocked {
        TrayHealth::Tripped
    } else if last.cache_status.is_avoidable_miss() {
        TrayHealth::Miss
    } else if !last.guardrail.warnings.is_empty()
        || matches!(
            last.cache_status,
            CacheStatus::MissTtlExpired | CacheStatus::MissUpstreamEvicted
        )
    {
        TrayHealth::Warning
    } else {
        TrayHealth::Healthy
    };

    TodaySummary {
        turn_count: turns.len() as u64,
        session_count: sessions.len() as u64,
        actual_cost_usd: round6(actual_cost),
        saved_by_cache_usd: round6(saved),
        wasted_miss_usd: round6(wasted),
        prevented_waste_usd: round6(prevented),
        simulated_savings_usd: round6(simulated),
        cache_hit_ratio: if total_input == 0 {
            0.0
        } else {
            total_cache_read as f64 / total_input as f64
        },
        avoidable_miss_count: avoidable_miss,
        unpriced_turn_count: unpriced_count,
        active_alerts,
        health,
    }
}

/// 聚合跨会话/单会话的 MCP Schema 膨胀与僵尸工具税。
fn aggregate_mcp_audit(
    turns: &[TurnRecord],
    manual_mappings: &BTreeMap<String, String>,
) -> Vec<McpServerAudit> {
    #[derive(Default)]
    struct ToolAcc {
        server_group: String,
        turns_injected: u64,
        total_tokens: u64,
        cost_usd: f64,
        has_cost: bool,
        times_invoked: u64,
    }

    let mut per_tool: BTreeMap<String, ToolAcc> = BTreeMap::new();

    for turn in turns {
        let total_input = turn.usage.total_input_tokens().max(1) as f64;
        let turn_input_cost = turn.cost.actual_cost_usd;

        for tool in &turn.tools {
            let server = manual_mappings
                .get(&tool.name)
                .cloned()
                .unwrap_or_else(|| tool.server_group.clone());
            let entry = per_tool.entry(tool.name.clone()).or_default();
            entry.server_group = server;
            entry.turns_injected += 1;
            entry.total_tokens += tool.est_tokens;
            if let Some(cost) = turn_input_cost {
                let share = (tool.est_tokens as f64 / total_input).min(1.0);
                entry.cost_usd += cost * share;
                entry.has_cost = true;
            }
        }
        for call in &turn.response_summary.tool_calls {
            if let Some(entry) = per_tool.get_mut(&call.name) {
                entry.times_invoked += 1;
            }
        }
    }

    let mut by_server: BTreeMap<String, Vec<ToolAuditItem>> = BTreeMap::new();
    for (name, acc) in per_tool {
        let avg_tokens = if acc.turns_injected > 0 {
            acc.total_tokens / acc.turns_injected
        } else {
            0
        };
        let is_zombie = acc.times_invoked == 0 && acc.turns_injected >= 3;
        by_server
            .entry(acc.server_group.clone())
            .or_default()
            .push(ToolAuditItem {
                name,
                server_group: acc.server_group,
                avg_schema_tokens: avg_tokens,
                turns_injected: acc.turns_injected,
                total_injected_tokens: acc.total_tokens,
                estimated_schema_cost_usd: acc.has_cost.then_some(round6(acc.cost_usd)),
                times_invoked: acc.times_invoked,
                is_zombie,
            });
    }

    let mut servers: Vec<McpServerAudit> = by_server
        .into_iter()
        .map(|(server_group, mut tools)| {
            tools.sort_by(|a, b| b.total_injected_tokens.cmp(&a.total_injected_tokens));
            let zombie_tool_count = tools.iter().filter(|t| t.is_zombie).count();
            let avg_schema_tokens_per_turn = tools.iter().map(|t| t.avg_schema_tokens).sum();
            let total_injected_tokens = tools.iter().map(|t| t.total_injected_tokens).sum();
            let total_invocations = tools.iter().map(|t| t.times_invoked).sum();
            let any_cost = tools.iter().any(|t| t.estimated_schema_cost_usd.is_some());
            let total_cost: f64 = tools
                .iter()
                .filter_map(|t| t.estimated_schema_cost_usd)
                .sum();
            McpServerAudit {
                server_group,
                tool_count: tools.len(),
                zombie_tool_count,
                avg_schema_tokens_per_turn,
                total_injected_tokens,
                estimated_schema_cost_usd: any_cost.then_some(round6(total_cost)),
                total_invocations,
                tools,
            }
        })
        .collect();

    servers.sort_by(|a, b| b.total_injected_tokens.cmp(&a.total_injected_tokens));
    servers
}

fn round6(v: f64) -> f64 {
    (v * 1_000_000.0).round() / 1_000_000.0
}

fn parse_source(s: &str) -> SessionSource {
    match s {
        "ci_run" => SessionSource::CiRun,
        _ => SessionSource::Interactive,
    }
}

fn parse_protocol(s: &str) -> WireProtocol {
    match s {
        "openai-chat" => WireProtocol::OpenaiChat,
        "openai-responses" => WireProtocol::OpenaiResponses,
        _ => WireProtocol::Anthropic,
    }
}

fn parse_dt(s: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(s)
        .map(|d| d.with_timezone(&Utc))
        .unwrap_or_else(|_| Utc::now())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{CostBreakdown, GuardrailAction, ResponseSummary, TokenUsage};
    use tempfile::tempdir;

    #[test]
    fn sqlite_content_addressed_blobs_deduplicate_50x() {
        let dir = tempdir().unwrap();
        let store = Store::open_sqlite(&dir.path().join("data.db")).unwrap();
        let payload = "You are a helpful coding assistant. ".repeat(1000);
        let mut hashes = Vec::new();
        for _ in 0..50 {
            hashes.push(store.put_blob(payload.as_bytes()).unwrap());
        }
        assert!(hashes.iter().all(|h| h == &hashes[0]));
        assert_eq!(store.blob_count().unwrap(), 1);
        let loaded = store.get_blob_text(&hashes[0]).unwrap().unwrap();
        assert_eq!(loaded, payload);
    }

    #[test]
    fn ephemeral_store_writes_nothing_to_disk() {
        let store = Store::new_ephemeral();
        assert!(store.is_ephemeral());
        assert!(store.db_path().is_none());
        let h = store.put_blob(b"secret prompt").unwrap();
        assert_eq!(store.get_blob_text(&h).unwrap().unwrap(), "secret prompt");
    }

    #[test]
    fn today_summary_excludes_ci_run_sessions() {
        let dir = tempdir().unwrap();
        let store = Store::open_sqlite(&dir.path().join("data.db")).unwrap();
        let make_turn = |id: &str, sid: &str, cost: f64| TurnRecord {
            id: id.into(),
            session_id: sid.into(),
            parent_turn_id: None,
            turn_index: 1,
            created_at: Utc::now(),
            latency_ms: 100,
            first_byte_ms: Some(20),
            protocol: WireProtocol::Anthropic,
            profile: "default".into(),
            model: "claude-sonnet-4-5".into(),
            stream: false,
            status_code: 200,
            usage: TokenUsage {
                uncached_input_tokens: 1000,
                cache_read_tokens: 9000,
                output_tokens: 100,
                ..Default::default()
            },
            cost: CostBreakdown {
                unpriced: false,
                actual_cost_usd: Some(cost),
                saved_by_cache_usd: Some(0.02),
                wasted_miss_usd: Some(0.0),
                prevented_waste_usd: Some(0.0),
                simulated_savings_usd: None,
            },
            cache_status: CacheStatus::Hit,
            raw_cache_status: CacheStatus::Hit,
            expected_cacheable_prefix_tokens: 9000,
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

        store
            .record_turn(
                &make_turn("t1", "s1", 1.25),
                SessionSource::Interactive,
                "dev",
            )
            .unwrap();
        store
            .record_turn(&make_turn("t2", "s2", 9.99), SessionSource::CiRun, "ci")
            .unwrap();

        let summary = store.today_summary().unwrap();
        assert_eq!(summary.turn_count, 1);
        assert!((summary.actual_cost_usd - 1.25).abs() < 1e-6);
    }
}
