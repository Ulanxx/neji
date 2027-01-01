//! Neji 无头单二进制 CLI（`neji start` / `neji run` / `neji status` / `neji report`）。

use axum::Router;
use clap::{Parser, Subcommand, ValueEnum};
use neji_core::config::{
    default_config_path, default_data_dir, default_db_path, default_runtime_path, NejiConfig,
};
use neji_core::control::{
    control_api_router, probe_running_instance, ControlState, RuntimeMetadata,
};
use neji_core::guardrail::detect_repeated_tool_loop;
use neji_core::proxy::NejiEngine;
use neji_core::storage::Store;
use neji_core::types::{CacheStatus, GuardMode, SessionSource, TurnRecord};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use tokio::net::TcpListener;
use tower_http::services::ServeDir;

#[derive(Parser, Debug)]
#[command(
    name = "neji",
    version,
    about = "Neji — Local LLM Prompt Cache Prefix Diff, MCP Audit & Circuit Breaker Proxy"
)]
struct Cli {
    /// 覆盖默认数据目录（默认 macOS: ~/Library/Application Support/cloud.zmzai.neji）
    #[arg(long, global = true)]
    data_dir: Option<PathBuf>,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// 启动常驻无头反向代理与本地控制面
    Start {
        /// 本地代理监听端口（默认读取配置 4318）
        #[arg(long)]
        port: Option<u16>,
        /// 本地控制面与可选 Web UI 端口（默认随机空闲端口）
        #[arg(long)]
        control_port: Option<u16>,
        /// 一键开启无损稳缓存（工具排序 + JSON Schema 键名规范化）
        #[arg(long)]
        stabilize: bool,
        /// 开启 Anthropic cache_control 自动断点补齐（关闭 dry-run）
        #[arg(long)]
        auto_breakpoints: bool,
        /// 熔断器模式（off / warn / block）
        #[arg(long, value_enum)]
        guard_mode: Option<CliGuardMode>,
        /// 覆盖单会话预算上限（美元）
        #[arg(long)]
        session_cap: Option<f64>,
        /// 覆盖单日非 CI 预算上限（美元）
        #[arg(long)]
        daily_cap: Option<f64>,
        /// 纯内存不落盘隐私模式（退出即销毁）
        #[arg(long)]
        ephemeral: bool,
        /// 指定独立 SQLite 数据库路径（允许与主实例并行）
        #[arg(long)]
        db: Option<PathBuf>,
        /// 在控制面端口同时挂载本地 Web 示波器 UI（自动附带随机 token）
        #[arg(long)]
        ui: bool,
        /// 指定静态前端 dist 目录（不传时自动探测仓库 dist）
        #[arg(long)]
        ui_dir: Option<PathBuf>,
    },

    /// 启动隔离临时代理包裹任意测试/Agent 命令并执行缓存与成本 CI 门禁
    Run {
        /// 允许的最大可避免 Cache Miss 率（0.0..=1.0，排除冷启动、TTL 过期与上游驱逐）
        #[arg(long)]
        max_miss_rate: Option<f64>,
        /// 允许的本次运行总花费上限（美元）
        #[arg(long)]
        max_cost: Option<f64>,
        /// 存在可无损修复的入站排序/断点问题即失败（始终校验入站 raw 请求）
        #[arg(long)]
        fail_on_stabilizable_miss: bool,
        /// 侦测到重复工具调用死循环特征即失败
        #[arg(long)]
        fail_on_loop: bool,
        /// 运行时开启无损稳缓存
        #[arg(long)]
        stabilize: bool,
        /// 将本次 CI 流量打 `ci_run` 标签写入共享库（仍排除在日常每日预算外）
        #[arg(long)]
        persist: bool,
        /// 显式使用已配置的命名上游 Profile 替代自动继承宿主 BASE_URL
        #[arg(long)]
        profile: Option<String>,
        /// 以 JSON 格式输出最终汇总报告
        #[arg(long)]
        json: bool,
        /// 要执行的测试或 Agent 命令（放在 `--` 之后）
        #[arg(last = true, required = true)]
        cmd: Vec<String>,
    },

    /// 通过本地控制面查看运行中代理状态与今日四口径统计（支持 Ephemeral 模式）
    Status {
        #[arg(long)]
        json: bool,
    },

    /// 导出指定会话（默认最近活跃会话）的排查报告或 Coding Agent 修复指令
    Report {
        /// 目标会话 ID（省略则取最近活跃会话）
        session_id: Option<String>,
        #[arg(long, value_enum, default_value = "md")]
        format: ReportFormat,
        #[arg(long)]
        db: Option<PathBuf>,
    },
}

#[derive(Copy, Clone, Debug, ValueEnum)]
enum CliGuardMode {
    Off,
    Warn,
    Block,
}

impl From<CliGuardMode> for GuardMode {
    fn from(m: CliGuardMode) -> Self {
        match m {
            CliGuardMode::Off => GuardMode::Off,
            CliGuardMode::Warn => GuardMode::Warn,
            CliGuardMode::Block => GuardMode::Block,
        }
    }
}

#[derive(Copy, Clone, Debug, ValueEnum)]
enum ReportFormat {
    Md,
    Json,
    FixPrompt,
}

#[tokio::main]
async fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .with_target(false)
        .init();

    let cli = Cli::parse();
    let data_dir = cli.data_dir.unwrap_or_else(default_data_dir);

    match cli.command {
        Commands::Start {
            port,
            control_port,
            stabilize,
            auto_breakpoints,
            guard_mode,
            session_cap,
            daily_cap,
            ephemeral,
            db,
            ui,
            ui_dir,
        } => {
            cmd_start(
                data_dir,
                port,
                control_port,
                stabilize,
                auto_breakpoints,
                guard_mode.map(Into::into),
                session_cap,
                daily_cap,
                ephemeral,
                db,
                ui,
                ui_dir,
            )
            .await
        }
        Commands::Run {
            max_miss_rate,
            max_cost,
            fail_on_stabilizable_miss,
            fail_on_loop,
            stabilize,
            persist,
            profile,
            json,
            cmd,
        } => {
            cmd_run(
                data_dir,
                max_miss_rate,
                max_cost,
                fail_on_stabilizable_miss,
                fail_on_loop,
                stabilize,
                persist,
                profile,
                json,
                cmd,
            )
            .await
        }
        Commands::Status { json } => cmd_status(data_dir, json).await,
        Commands::Report {
            session_id,
            format,
            db,
        } => cmd_report(data_dir, session_id, format, db),
    }
}

#[allow(clippy::too_many_arguments)]
async fn cmd_start(
    data_dir: PathBuf,
    port: Option<u16>,
    control_port: Option<u16>,
    stabilize: bool,
    auto_breakpoints: bool,
    guard_mode: Option<GuardMode>,
    session_cap: Option<f64>,
    daily_cap: Option<f64>,
    ephemeral: bool,
    db_override: Option<PathBuf>,
    ui: bool,
    ui_dir: Option<PathBuf>,
) -> ExitCode {
    let config_path = default_config_path(&data_dir);
    let runtime_path = default_runtime_path(&data_dir);
    let is_isolated_db = db_override.is_some();

    // 单常驻主代理保护：使用共享数据目录时若已有存活实例，直接提示复用而非冲突双写
    if !is_isolated_db {
        if let Some((meta, status)) = probe_running_instance(&runtime_path).await {
            eprintln!(
                "Neji is already running (pid={}, proxy=http://{}, ephemeral={}).",
                meta.pid, status.proxy_addr, status.ephemeral
            );
            eprintln!(
                "Reuse it directly or pass `--port <PORT> --db <PATH>` to launch an isolated instance."
            );
            return ExitCode::from(2);
        }
    }

    let mut cfg = NejiConfig::load_or_default(&config_path);
    let listen_port = port.unwrap_or(cfg.listen_port);
    if stabilize {
        cfg.guardrails.stabilize_tools_order = true;
        cfg.guardrails.stabilize_schema_keys = true;
    }
    if auto_breakpoints {
        cfg.guardrails.auto_breakpoints = true;
        cfg.guardrails.auto_breakpoints_dry_run = false;
    }
    if let Some(gm) = guard_mode {
        cfg.guardrails.guard_mode = gm;
    }
    if let Some(sc) = session_cap {
        cfg.guardrails.session_cap_usd = Some(sc);
    }
    if let Some(dc) = daily_cap {
        cfg.guardrails.daily_cap_usd = Some(dc);
    }
    if ephemeral {
        cfg.ephemeral_mode = true;
    }

    let store = if cfg.ephemeral_mode {
        Arc::new(Store::new_ephemeral())
    } else {
        let db_path = db_override.unwrap_or_else(|| default_db_path(&data_dir));
        match Store::open_sqlite(&db_path) {
            Ok(s) => {
                let _ = s.prune(cfg.retention_days, cfg.max_db_mb);
                Arc::new(s)
            }
            Err(e) => {
                eprintln!("Failed to open SQLite store: {e}");
                return ExitCode::FAILURE;
            }
        }
    };

    let engine = NejiEngine::new(
        cfg.clone(),
        (!is_isolated_db).then_some(config_path),
        store,
        SessionSource::Interactive,
    );

    let proxy_listener = match TcpListener::bind(("127.0.0.1", listen_port)).await {
        Ok(l) => l,
        Err(e) => {
            eprintln!("Failed to bind proxy on 127.0.0.1:{listen_port}: {e}");
            return ExitCode::FAILURE;
        }
    };
    let proxy_addr = proxy_listener.local_addr().unwrap().to_string();

    let ctrl_port = control_port.unwrap_or(0);
    let ctrl_listener = match TcpListener::bind(("127.0.0.1", ctrl_port)).await {
        Ok(l) => l,
        Err(e) => {
            eprintln!("Failed to bind control server on 127.0.0.1:{ctrl_port}: {e}");
            return ExitCode::FAILURE;
        }
    };
    let control_addr = ctrl_listener.local_addr().unwrap().to_string();
    let control_token = RuntimeMetadata::generate_token();

    *engine.proxy_addr.write() = proxy_addr.clone();
    *engine.control_addr.write() = control_addr.clone();

    let meta = RuntimeMetadata {
        pid: std::process::id(),
        proxy_addr: proxy_addr.clone(),
        control_addr: control_addr.clone(),
        control_token: control_token.clone(),
        ephemeral: engine.store.is_ephemeral(),
        db_path: engine
            .store
            .db_path()
            .map(|p| p.to_string_lossy().to_string()),
        started_at: engine.started_at,
    };
    if !is_isolated_db {
        let _ = meta.save(&runtime_path);
    }

    let ctrl_state = ControlState {
        engine: Arc::clone(&engine),
        token: control_token.clone(),
        runtime_path: (!is_isolated_db).then_some(runtime_path.clone()),
    };
    let mut ctrl_router: Router = control_api_router(ctrl_state);

    let mut ui_url: Option<String> = None;
    if ui {
        if let Some(dist_path) = resolve_ui_dist_dir(ui_dir) {
            ctrl_router = ctrl_router.fallback_service(ServeDir::new(&dist_path));
            ui_url = Some(format!("http://{control_addr}/?token={control_token}"));
        } else {
            eprintln!(
                "Warning: `--ui` requested, but frontend dist directory was not found. Build with `pnpm build` or pass `--ui-dir`."
            );
        }
    }

    println!("Neji proxy listening on http://{proxy_addr}");
    println!("  export ANTHROPIC_BASE_URL=http://{proxy_addr}");
    println!("  export OPENAI_BASE_URL=http://{proxy_addr}/v1");
    println!(
        "  mode: {} | guard: {:?} | stabilize: {}",
        if engine.store.is_ephemeral() {
            "ephemeral (memory-only)"
        } else {
            "sqlite"
        },
        cfg.guardrails.guard_mode,
        cfg.guardrails.stabilize_tools_order || cfg.guardrails.stabilize_schema_keys
    );
    if let Some(url) = &ui_url {
        println!("  inspector UI: {url}");
    }

    let proxy_router = engine.proxy_router();
    let proxy_task = tokio::spawn(async move {
        let _ = axum::serve(proxy_listener, proxy_router).await;
    });
    let ctrl_task = tokio::spawn(async move {
        let _ = axum::serve(ctrl_listener, ctrl_router).await;
    });

    let _ = tokio::signal::ctrl_c().await;
    proxy_task.abort();
    ctrl_task.abort();
    if !is_isolated_db {
        RuntimeMetadata::remove_if_owned(&runtime_path, std::process::id());
    }
    println!("\nNeji stopped cleanly.");
    ExitCode::SUCCESS
}

#[allow(clippy::too_many_arguments)]
async fn cmd_run(
    data_dir: PathBuf,
    max_miss_rate: Option<f64>,
    max_cost: Option<f64>,
    fail_on_stabilizable_miss: bool,
    fail_on_loop: bool,
    stabilize: bool,
    persist: bool,
    profile: Option<String>,
    json_out: bool,
    cmd: Vec<String>,
) -> ExitCode {
    let config_path = default_config_path(&data_dir);
    let mut cfg = NejiConfig::load_or_default(&config_path);
    if stabilize {
        cfg.guardrails.stabilize_tools_order = true;
        cfg.guardrails.stabilize_schema_keys = true;
    }

    // 检查宿主是否已有运行中的 Neji 代理，防止串联形成回环死循环
    let existing_proxy_addr = probe_running_instance(&default_runtime_path(&data_dir))
        .await
        .map(|(m, _)| m.proxy_addr);

    // 解析上游串联：若显式传 --profile 则优先用之，否则自动继承宿主 ANTHROPIC_BASE_URL / OPENAI_BASE_URL
    if let Some(prof_name) = &profile {
        let Some(p) = cfg.profiles.get(prof_name).cloned() else {
            eprintln!("Unknown profile `{prof_name}` in config.");
            return ExitCode::from(2);
        };
        cfg.default_anthropic_upstream = p.upstream_base_url.clone();
        cfg.default_openai_upstream = p.upstream_base_url;
    } else {
        if let Ok(host_anth) = std::env::var("ANTHROPIC_BASE_URL") {
            let trimmed = host_anth.trim();
            if !trimmed.is_empty() {
                if is_self_loop_url(trimmed, existing_proxy_addr.as_deref()) {
                    eprintln!(
                        "Refusing to chain ANTHROPIC_BASE_URL={trimmed}: points to an existing local Neji proxy (loop detected)."
                    );
                    return ExitCode::from(2);
                }
                cfg.default_anthropic_upstream = trimmed.to_string();
            }
        }
        if let Ok(host_oai) = std::env::var("OPENAI_BASE_URL") {
            let trimmed = host_oai.trim();
            if !trimmed.is_empty() {
                if is_self_loop_url(trimmed, existing_proxy_addr.as_deref()) {
                    eprintln!(
                        "Refusing to chain OPENAI_BASE_URL={trimmed}: points to an existing local Neji proxy (loop detected)."
                    );
                    return ExitCode::from(2);
                }
                cfg.default_openai_upstream = trimmed.to_string();
            }
        }
    }

    // 默认使用隔离临时 SQLite 库（绝不污染日常今日账单）；--persist 时带 ci_run 标签入共享库
    let _temp_guard;
    let store = if persist {
        _temp_guard = None;
        match Store::open_sqlite(&default_db_path(&data_dir)) {
            Ok(s) => Arc::new(s),
            Err(e) => {
                eprintln!("Failed to open shared store: {e}");
                return ExitCode::FAILURE;
            }
        }
    } else {
        let tmp = tempfile::tempdir().expect("创建临时目录失败");
        let db = tmp.path().join("ci-run.db");
        let s = Store::open_sqlite(&db).expect("创建临时 SQLite 失败");
        _temp_guard = Some(tmp);
        Arc::new(s)
    };

    let engine = NejiEngine::new(cfg.clone(), None, store, SessionSource::CiRun);
    let listener = match TcpListener::bind("127.0.0.1:0").await {
        Ok(l) => l,
        Err(e) => {
            eprintln!("Failed to bind ephemeral proxy: {e}");
            return ExitCode::FAILURE;
        }
    };
    let proxy_addr = listener.local_addr().unwrap().to_string();
    *engine.proxy_addr.write() = proxy_addr.clone();

    let run_started = chrono::Utc::now();
    let router = engine.proxy_router();
    let server_task = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    // 拉起用户测试/Agent 子进程并注入临时代理环境变量
    let (program, args) = (&cmd[0], &cmd[1..]);
    let child_status = match tokio::process::Command::new(program)
        .args(args)
        .env("ANTHROPIC_BASE_URL", format!("http://{proxy_addr}"))
        .env("OPENAI_BASE_URL", format!("http://{proxy_addr}/v1"))
        .status()
        .await
    {
        Ok(st) => st,
        Err(e) => {
            server_task.abort();
            eprintln!("Failed to spawn command `{program}`: {e}");
            return ExitCode::FAILURE;
        }
    };

    // 稍作等待确保最后一帧 SSE 旁路落盘完成
    tokio::time::sleep(std::time::Duration::from_millis(120)).await;
    server_task.abort();

    let all_turns: Vec<TurnRecord> = engine
        .store
        .recent_turns(2000)
        .unwrap_or_default()
        .into_iter()
        .filter(|t| t.created_at >= run_started)
        .collect();

    let report = evaluate_ci_gates(
        &all_turns,
        cfg.guardrails.loop_threshold as usize,
        max_miss_rate,
        max_cost,
        fail_on_stabilizable_miss,
        fail_on_loop,
    );

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).unwrap_or_default()
        );
    } else {
        print_ci_summary(&report);
    }

    if !child_status.success() {
        let code = child_status.code().unwrap_or(1) as u8;
        return ExitCode::from(if code == 0 { 1 } else { code });
    }
    if !report.gate_passed {
        return ExitCode::from(3);
    }
    ExitCode::SUCCESS
}

#[derive(serde::Serialize)]
struct CiGateReport {
    total_turns: usize,
    evaluable_turns: usize,
    avoidable_misses: usize,
    stabilizable_raw_misses: usize,
    loop_detected: bool,
    miss_rate: f64,
    total_cost_usd: f64,
    total_saved_usd: f64,
    total_wasted_usd: f64,
    unpriced_turns: usize,
    gate_passed: bool,
    failures: Vec<String>,
}

fn evaluate_ci_gates(
    turns: &[TurnRecord],
    loop_threshold: usize,
    max_miss_rate: Option<f64>,
    max_cost: Option<f64>,
    fail_on_stabilizable_miss: bool,
    fail_on_loop: bool,
) -> CiGateReport {
    // 排除冷启动、TTL 自然过期、上游驱逐后的可评估轮次
    let evaluable: Vec<&TurnRecord> = turns
        .iter()
        .filter(|t| {
            !matches!(
                t.cache_status,
                CacheStatus::ColdStart
                    | CacheStatus::MissTtlExpired
                    | CacheStatus::MissUpstreamEvicted
            )
        })
        .collect();

    let avoidable_misses = evaluable
        .iter()
        .filter(|t| t.cache_status.is_avoidable_miss())
        .count();
    let miss_rate = if evaluable.is_empty() {
        0.0
    } else {
        avoidable_misses as f64 / evaluable.len() as f64
    };

    // 始终检验入站 raw 请求，确保即使开着 --stabilize 也不会放过源码中的排序/断点 Bug
    let stabilizable_raw_misses = turns
        .iter()
        .filter(|t| t.raw_cache_status.is_stabilizable())
        .count();

    // 使用 fold(0.0, ...) 避免 Rust 空 f64 迭代器 sum() 返回 IEEE-754 负零 (-0.0)
    let total_cost_usd: f64 = turns
        .iter()
        .filter_map(|t| t.cost.actual_cost_usd)
        .fold(0.0, |acc, v| acc + v);
    let total_saved_usd: f64 = turns
        .iter()
        .filter_map(|t| t.cost.saved_by_cache_usd)
        .fold(0.0, |acc, v| acc + v);
    let total_wasted_usd: f64 = turns
        .iter()
        .filter_map(|t| t.cost.wasted_miss_usd)
        .fold(0.0, |acc, v| acc + v);
    let unpriced_turns = turns.iter().filter(|t| t.cost.unpriced).count();

    // 按会话分组检查重复工具死循环
    let mut by_session: std::collections::BTreeMap<&str, Vec<TurnRecord>> =
        std::collections::BTreeMap::new();
    for t in turns {
        by_session
            .entry(t.session_id.as_str())
            .or_default()
            .push(t.clone());
    }
    let loop_detected = by_session
        .values()
        .any(|st| detect_repeated_tool_loop(st, loop_threshold).is_some());

    let mut failures = Vec::new();
    if let Some(limit) = max_miss_rate {
        if miss_rate > limit {
            failures.push(format!(
                "Avoidable cache miss rate {:.1}% exceeded --max-miss-rate {:.1}% ({avoidable_misses}/{})",
                miss_rate * 100.0,
                limit * 100.0,
                evaluable.len()
            ));
        }
    }
    if let Some(limit) = max_cost {
        if total_cost_usd > limit {
            failures.push(format!(
                "Total run cost ${:.4} exceeded --max-cost ${:.4}",
                total_cost_usd, limit
            ));
        }
    }
    if fail_on_stabilizable_miss && stabilizable_raw_misses > 0 {
        failures.push(format!(
            "Detected {stabilizable_raw_misses} inbound stabilizable cache miss(es) (tool/schema key order drift or missing/partial Anthropic breakpoint)"
        ));
    }
    if fail_on_loop && loop_detected {
        failures.push("Detected repeated identical tool-call loop during run".to_string());
    }

    CiGateReport {
        total_turns: turns.len(),
        evaluable_turns: evaluable.len(),
        avoidable_misses,
        stabilizable_raw_misses,
        loop_detected,
        miss_rate,
        total_cost_usd,
        total_saved_usd,
        total_wasted_usd,
        unpriced_turns,
        gate_passed: failures.is_empty(),
        failures,
    }
}

fn print_ci_summary(r: &CiGateReport) {
    println!("\n─── Neji CI Cache Audit ───────────────────────────────────");
    println!(
        "Turns: {} (evaluable: {}) | Avoidable Misses: {} ({:.1}%)",
        r.total_turns,
        r.evaluable_turns,
        r.avoidable_misses,
        r.miss_rate * 100.0
    );
    println!(
        "Cost: ${:.4} | Saved by cache: ${:.4} | Wasted: ${:.4}{}",
        r.total_cost_usd,
        r.total_saved_usd,
        r.total_wasted_usd,
        if r.unpriced_turns > 0 {
            format!(" ({} unpriced turns)", r.unpriced_turns)
        } else {
            String::new()
        }
    );
    println!(
        "Inbound stabilizable misses: {} | Tool loop: {}",
        r.stabilizable_raw_misses,
        if r.loop_detected { "YES" } else { "no" }
    );
    if r.gate_passed {
        println!("Result: PASS");
    } else {
        println!("Result: FAIL");
        for f in &r.failures {
            println!("  ✗ {f}");
        }
    }
}

async fn cmd_status(data_dir: PathBuf, json_out: bool) -> ExitCode {
    let runtime_path = default_runtime_path(&data_dir);
    if let Some((_meta, status)) = probe_running_instance(&runtime_path).await {
        if json_out {
            println!(
                "{}",
                serde_json::to_string_pretty(&status).unwrap_or_default()
            );
        } else {
            println!("Neji status: RUNNING (pid={})", status.pid);
            println!("  Proxy:     http://{}", status.proxy_addr);
            println!("  Control:   http://{}", status.control_addr);
            println!(
                "  Storage:   {}",
                if status.ephemeral {
                    "ephemeral (memory-only)"
                } else {
                    status.db_path.as_deref().unwrap_or("sqlite")
                }
            );
            println!(
                "  Guardrail: mode={:?} | stabilize_order={} | stabilize_keys={} | auto_bp={} (dry_run={})",
                status.guard_mode,
                status.stabilize_tools_order,
                status.stabilize_schema_keys,
                status.auto_breakpoints,
                status.auto_breakpoints_dry_run
            );
            println!(
                "  Today:     {} turns | cost=${:.4} | saved=${:.4} | wasted=${:.4} | prevented=${:.4} | hit={:.1}%",
                status.today.turn_count,
                status.today.actual_cost_usd,
                status.today.saved_by_cache_usd,
                status.today.wasted_miss_usd,
                status.today.prevented_waste_usd,
                status.today.cache_hit_ratio * 100.0
            );
        }
        return ExitCode::SUCCESS;
    }

    if json_out {
        println!(
            "{}",
            serde_json::json!({ "running": false, "data_dir": data_dir })
        );
    } else {
        println!("Neji status: STOPPED (no active control endpoint)");
        let db = default_db_path(&data_dir);
        if db.exists() {
            if let Ok(store) = Store::open_sqlite(&db) {
                if let Ok(today) = store.today_summary() {
                    println!(
                        "  Today (from SQLite): {} turns | cost=${:.4} | saved=${:.4} | wasted=${:.4}",
                        today.turn_count,
                        today.actual_cost_usd,
                        today.saved_by_cache_usd,
                        today.wasted_miss_usd
                    );
                }
            }
        }
    }
    ExitCode::SUCCESS
}

fn cmd_report(
    data_dir: PathBuf,
    session_id: Option<String>,
    format: ReportFormat,
    db_override: Option<PathBuf>,
) -> ExitCode {
    let db = db_override.unwrap_or_else(|| default_db_path(&data_dir));
    let store = match Store::open_sqlite(&db) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("Failed to open database at {}: {e}", db.display());
            return ExitCode::FAILURE;
        }
    };

    let target_sid = match session_id {
        Some(id) => id,
        None => match store
            .list_sessions(1)
            .ok()
            .and_then(|v| v.into_iter().next())
        {
            Some(s) => s.id,
            None => {
                eprintln!("No recorded sessions found.");
                return ExitCode::FAILURE;
            }
        },
    };

    let turns = match store.get_session_turns(&target_sid) {
        Ok(t) if !t.is_empty() => t,
        _ => {
            eprintln!("Session `{target_sid}` not found or has no turns.");
            return ExitCode::FAILURE;
        }
    };

    match format {
        ReportFormat::Json => {
            println!(
                "{}",
                serde_json::to_string_pretty(&turns).unwrap_or_default()
            );
        }
        ReportFormat::FixPrompt => {
            let prompts: Vec<&str> = turns
                .iter()
                .filter_map(|t| t.fix_prompt.as_deref())
                .collect();
            if prompts.is_empty() {
                println!("No avoidable cache issues detected in session `{target_sid}`.");
            } else {
                println!("{}", prompts.join("\n\n---\n\n"));
            }
        }
        ReportFormat::Md => {
            let total_cost: f64 = turns.iter().filter_map(|t| t.cost.actual_cost_usd).sum();
            let total_wasted: f64 = turns.iter().filter_map(|t| t.cost.wasted_miss_usd).sum();
            let total_saved: f64 = turns.iter().filter_map(|t| t.cost.saved_by_cache_usd).sum();
            println!("# Neji Session Report: `{target_sid}`\n");
            println!(
                "- Model: `{}` ({})\n- Turns: {}\n- Actual Cost: `${:.4}` | Saved: `${:.4}` | Wasted: `${:.4}`\n",
                turns[0].model,
                turns[0].protocol.as_str(),
                turns.len(),
                total_cost,
                total_saved,
                total_wasted
            );
            println!("| Turn | Status | Input | Cache Read | Cost | Wasted | Divergence |");
            println!("| --- | --- | ---: | ---: | ---: | ---: | --- |");
            for t in &turns {
                let div = t
                    .first_divergence
                    .as_ref()
                    .map(|d| format!("`{}` L{}", d.json_path, d.line_no))
                    .unwrap_or_else(|| "-".into());
                let cost_s = t
                    .cost
                    .actual_cost_usd
                    .map(|v| format!("${v:.4}"))
                    .unwrap_or_else(|| "Unpriced".into());
                let waste_s = t
                    .cost
                    .wasted_miss_usd
                    .map(|v| format!("${v:.4}"))
                    .unwrap_or_else(|| "-".into());
                println!(
                    "| #{} | `{}` | {} | {} | {} | {} | {} |",
                    t.turn_index,
                    t.cache_status.as_str(),
                    t.usage.total_input_tokens(),
                    t.usage.cache_read_tokens,
                    cost_s,
                    waste_s,
                    div
                );
            }
        }
    }

    ExitCode::SUCCESS
}

fn is_self_loop_url(raw_url: &str, existing_proxy_addr: Option<&str>) -> bool {
    let Ok(parsed) = url::Url::parse(raw_url) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let is_loopback = host == "127.0.0.1" || host == "localhost" || host == "::1";
    if !is_loopback {
        return false;
    }
    let port = parsed.port_or_known_default().unwrap_or(80);
    if let Some(addr) = existing_proxy_addr {
        if let Some((_, p_str)) = addr.rsplit_once(':') {
            if p_str.parse::<u16>().ok() == Some(port) {
                return true;
            }
        }
    }
    false
}

fn resolve_ui_dist_dir(explicit: Option<PathBuf>) -> Option<PathBuf> {
    if let Some(dir) = explicit {
        if dir.join("index.html").exists() {
            return Some(dir);
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        let candidate = cwd.join("dist");
        if candidate.join("index.html").exists() {
            return Some(candidate);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            for rel in ["dist", "../dist", "../../dist"] {
                let c = parent.join(rel);
                if c.join("index.html").exists() {
                    return Some(c);
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn self_loop_detector_blocks_chaining_into_running_neji() {
        assert!(is_self_loop_url(
            "http://127.0.0.1:4318",
            Some("127.0.0.1:4318")
        ));
        assert!(is_self_loop_url(
            "http://localhost:4318/v1",
            Some("127.0.0.1:4318")
        ));
        assert!(!is_self_loop_url(
            "http://127.0.0.1:9999/v1",
            Some("127.0.0.1:4318")
        ));
        assert!(!is_self_loop_url(
            "https://api.openai.com/v1",
            Some("127.0.0.1:4318")
        ));
    }

    #[test]
    fn ci_gate_checks_inbound_raw_even_when_stabilized() {
        let t = TurnRecord {
            id: "t1".into(),
            session_id: "s1".into(),
            parent_turn_id: None,
            turn_index: 2,
            created_at: chrono::Utc::now(),
            latency_ms: 20,
            first_byte_ms: Some(10),
            protocol: neji_core::types::WireProtocol::Anthropic,
            profile: "default".into(),
            model: "claude-sonnet-4-5".into(),
            stream: false,
            status_code: 200,
            usage: neji_core::types::TokenUsage {
                cache_read_tokens: 10_000,
                uncached_input_tokens: 200,
                output_tokens: 50,
                ..Default::default()
            },
            cost: neji_core::types::CostBreakdown {
                unpriced: false,
                actual_cost_usd: Some(0.01),
                saved_by_cache_usd: Some(0.03),
                wasted_miss_usd: Some(0.0),
                prevented_waste_usd: Some(0.03),
                simulated_savings_usd: None,
            },
            cache_status: CacheStatus::Hit,
            raw_cache_status: CacheStatus::MissKeyOrToolOrder,
            expected_cacheable_prefix_tokens: 10_000,
            first_divergence: None,
            raw_first_divergence: None,
            raw_refs: vec![],
            sent_refs: vec![],
            response_summary: Default::default(),
            tools: vec![],
            guardrail: Default::default(),
            fix_prompt: None,
            notes: vec![],
        };
        let report = evaluate_ci_gates(&[t], 5, Some(0.10), Some(1.0), true, false);
        assert!(
            !report.gate_passed,
            "开启 --fail-on-stabilizable-miss 时即使上游变绿也应卡住 CI"
        );
        assert_eq!(report.stabilizable_raw_misses, 1);
    }
}
