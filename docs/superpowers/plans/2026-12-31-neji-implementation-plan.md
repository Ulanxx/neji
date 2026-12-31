# Neji — 分步工程实施计划

- **关联设计文档**：[2026-12-31-neji-design.md](../specs/2026-12-31-neji-design.md)
- **项目目录**：`neji/`
- **产品标识**：App 名称 `Neji` · CLI 命令 `neji` · Bundle ID `cloud.zmzai.neji`
- **技术栈**：Rust `1.94` Cargo Workspace（`neji-core` / `neji-cli` / `src-tauri`）+ Tauri 2 + `axum` + `reqwest` + `rusqlite (bundled)` + Vite + React 19 + TypeScript + Zustand

---

## 仓库目录规划

```text
neji/
├── Cargo.toml                         # Workspace: crates/neji-core, crates/neji-cli, src-tauri
├── package.json                       # Vite + React 19 + TypeScript + Vitest + Tauri CLI
├── docs/superpowers/
│   ├── specs/2026-12-31-neji-design.md
│   └── plans/2026-12-31-neji-implementation-plan.md
├── crates/
│   ├── neji-core/                     # 零 GUI 依赖纯 Rust 引擎
│   │   └── src/
│   │       ├── config.rs              # 配置模型、Profile（wire_protocol + cache_dialect）、三态护栏规则
│   │       ├── pricing.rs             # 内置模型单价表、日期后缀匹配、Unpriced 降级、自定义覆盖表
│   │       ├── storage/               # rusqlite (WAL) + SHA-256 内容寻址 flate2 压缩 Blob + Ephemeral 内存后端
│   │       ├── protocol/              # Anthropic Messages / OpenAI Chat / OpenAI Responses 解析与 SSE 增量器
│   │       ├── guardrail/             # 断点安全工具与 Schema 排序、Anthropic 自动断点、三态熔断器与持续失血告警
│   │       ├── session.rs             # 双轨会话归簇（显式头/previous_response_id + 30m 前缀自动续链）
│   │       ├── diff.rs                # raw/sent 双轨展开、首次字节/行分叉定位、10 类 CacheStatus 与 Fix Prompt 生成
│   │       ├── mcp_audit.rs           # 命名空间聚类、.mcp.json 被动解析、手动归组表与僵尸工具税聚合
│   │       ├── proxy.rs               # axum 反向代理、SSE 零缓冲 Byte Tee、400 回退、鉴权头脱敏
│   │       ├── control.rs             # runtime.json 单主检测、本地控制面（status / override / rules / events SSE）
│   │       └── event_bus.rs           # tokio::sync::broadcast 实时事件流
│   └── neji-cli/                      # 单二进制无头 CLI（产出 `neji`）
│       └── src/
│           ├── main.rs                # start / run / report / status / config 子命令
│           └── web_ui.rs              # 可选 --ui 本地受保护静态画板与 API 挂载
├── src-tauri/                         # Tauri 2 macOS 原生菜单栏桌面壳
│   ├── tauri.conf.json                # 主窗口 + 420×540 无框 Popover 窗口配置
│   └── src/
│       ├── lib.rs                     # 应用初始化、内嵌代理/附着已有控制面、关窗菜单栏保活
│       ├── tray.rs                    # 顶部菜单栏实时状态图标/数字更新与 Popover 贴顶定位
│       └── commands.rs                # 前端 Tauri IPC 命令与事件桥接
├── src/                               # Vite + React 19 前端（Popover + Main 双入口共享组件）
│   ├── transport/                     # 统一 UiTransport（Tauri IPC/Events 与 CLI HTTP/SSE 自动切换）
│   ├── store/                         # Zustand 状态库（实时轮次、会话、护栏三态、i18n）
│   ├── components/
│   │   ├── OscilloscopeStrip.tsx      # 最近 20 轮红/绿/橙/灰实时示波柱
│   │   ├── PrefixDiffView.tsx         # Sent/Raw 双轨首分叉行高亮 + 响应复盘抽屉 + Copy Fix Prompt
│   │   ├── McpAuditView.tsx           # MCP Server 占比条 + 僵尸工具清单 + 一键归组
│   │   └── GuardrailPanel.tsx         # 无损稳缓存、三态熔断保险栓、单价补录、Profile 与隐私模式
│   ├── PopoverApp.tsx                 # 420×540 菜单栏速览示波器
│   └── MainApp.tsx                    # 三栏完整分析工作台
└── scripts/
    └── demo-agent-traffic.mjs         # 一键复现 15 秒 X 演示的模拟 Agent 流量脚本（排序漂移/时间戳/恢复变绿）
```

---

## 分阶段里程碑与验收门禁

### M1 · 建仓脚手架、定价表与内容寻址存储（`neji-core` 地基）
- **核心交付**：
  1. 初始化 `neji/` 仓库并归档设计文档与实施计划；
  2. 搭好 Cargo Workspace 与前端 `package.json` / `vite.config.ts` / `tsconfig.json`；
  3. 实现 `config.rs`（配置加载/保存、Profile 线协议与缓存方言分离、护栏三态 `off | warn | block` 默认 `warn`）；
  4. 实现 `pricing.rs`（内置主流 Claude / OpenAI 模型最新单价与 5m/1h 缓存倍率、日期后缀归并、未知模型 `Unpriced` 返回 `None`、本地自定义覆盖单价）；
  5. 实现 `storage/`（`rusqlite bundled` WAL schema：`blobs` 内容寻址 `flate2` 压缩表、`sessions`、`turns`、`turn_tool_uses`、`mcp_mappings`、`daily_overrides`；同时提供 `EphemeralStore` 纯内存模式与 14 天 / 500MB 自动滚动清理）。
- **验收标准**：`cargo test -p neji-core` 全绿（验证相同 30KB system prompt 写入 50 次仅占 1 份 Blob、Ephemeral 模式零磁盘文件、未知模型返回 `None` 不 panic、自定义单价覆盖生效）。

### M2 · 三协议解析、SSE 零缓冲代理与无损护栏/熔断器
- **核心交付**：
  1. 实现 `protocol/`：Anthropic `/v1/messages`、OpenAI `/v1/chat/completions`、OpenAI `/v1/responses` 的请求结构化抽取（含 `tools` / `system` / `instructions` / `messages` / `input` / `cache_control`）与 SSE 增量解析（提取 `usage`、`stop_reason`、重组回复文本与完整工具调用参数）；
  2. 实现 `guardrail/`：
     - **断点安全无损规范化**：递归 JSON Object key 排序；`tools[]` 排序自动保护原末尾 `cache_control` 迁回新末尾，多段手动断点仅区间内排序；
     - **Anthropic 自动断点补齐**：守 4 断点上限、不改已有 TTL、Dry-Run 计算独立 `simulated_savings_usd`；
     - **三态熔断器**：`session_cap`、`daily_cap`（排除 `ci_run`）、重复工具调用死循环侦测（默认 `N=5`）；独立持续失血告警永不触发 `429`；`block` 态返回协议标准格式 HTTP `429` + `X-Neji-Tripped` 头；支持单次放行 `+1` 轮与临时提高本会话上限 `+$5`；
  3. 实现 `proxy.rs`：`axum` 回环路由（自动路径识别 + `/u/<profile>/...` + 非推理端点透明透传）、`reqwest` 连接池、SSE Byte-Stream Tee 零缓冲透传、OpenAI `stream_options.include_usage` 注入与 400 自动回退、Anthropic 自动断点 400 回退、鉴权头严格只透传不落盘。
- **验收标准**：基于内置本地 Mock 上游服务跑通集成测试——验证流式分块边到边到达、Anthropic 末尾断点排序不丢缓存、4 断点不越界、自动注入遇 400 无感回退、死循环在 `warn` 态放行而在 `block` 态拦截返回标准 `429`、SQLite 与事件总线中零鉴权头残留。

### M3 · 会话归簇、双轨 Prefix Diff 与 MCP 工具税审计
- **核心交付**：
  1. 实现 `session.rs`：显式键（`x-neji-session` / `prompt_cache_key` / `previous_response_id` 本地链还原）+ 30 分钟活跃池隐式前缀指纹续链 + 跨会话首轮复用提示；
  2. 实现 `diff.rs`：双轨（`raw` + `sent`）协议前缀展开、字节/行级首次分叉点精确定位、全部 10 类 `CacheStatus`（含 `miss_partial_breakpoint` 与 `miss_upstream_evicted`）、四口径账本（`actual` / `saved` / `wasted` / `prevented`）及结构化 Fix Prompt 生成器；
  3. 实现 `mcp_audit.rs`：工具 token 估算、命名空间自动聚类、`.mcp.json` 被动解析与 UI/CLI 手动归组持久化、僵尸工具税（`times_invoked == 0 && turns_injected >= 3`）聚合。
- **验收标准**：构造完整测试矩阵覆盖全部 10 类 `CacheStatus`、双轨 `prevented_waste_usd` 精确核算、`previous_response_id` 链式回溯、`.mcp.json` 被动解析与僵尸工具识别，全部单测全绿。

### M4 · 本地控制面与零依赖单二进制 CLI（`neji`）
- **核心交付**：
  1. 实现 `control.rs`：`runtime.json` 存活检测（单常驻主代理防冲突）、受 token / `0600` UDS 保护的本地控制面（`GET /status`、`GET /sessions`、`GET /sessions/:id`、`GET /mcp-audit`、`POST /guardrails`、`POST /override`、`POST /pricing`、`POST /mcp-mapping`、`GET /events` SSE）；
  2. 实现 `crates/neji-cli`：
     - `neji start`（支持 `--port`、`--stabilize`、`--auto-breakpoints`、`--guard-mode`、`--ephemeral`、`--db`、`--ui`）；
     - `neji run -- <cmd>`（随机端口、自动继承并防自环串联宿主 `ANTHROPIC_BASE_URL` / `OPENAI_BASE_URL`、默认隔离临时库/`--persist` 写 `ci_run` 标签、完整 CI 门禁断言与非零退出码）；
     - `neji report`（`json | md | fix-prompt`）与 `neji status`（走控制面兼容 Ephemeral 态）。
- **验收标准**：真实跑通 `neji run --fail-on-stabilizable-miss -- <mock-agent>` 验证故障退出码非零与修复后返回 0；验证 `neji start --ephemeral` 运行期间 `neji status` 精准读出运行态与护栏开关。

### M5 · 前端示波器与三栏分析台（Vite + React 19）
- **核心交付**：
  1. 实现 `UiTransport`（Tauri IPC/Events 与 CLI 本地 HTTP/SSE 双端统一契约）与 `i18n`（默认英文 + 一键切简体中文）；
  2. 实现高对比精密仪器视觉主题与 `PopoverApp`（`420×540`）：一键复制 `BASE_URL` 环境变量、今日三口径等宽数字、最近 20 轮红/绿/橙/灰实时示波柱、最新根因卡 + 一键开启无损稳缓存 + Copy Fix Prompt、`Warn ↔ Block` 保险栓与临时放行按钮；
  3. 实现 `MainApp` 三栏工作台：会话树与筛选 / `PrefixDiffView`（`Sent`/`Raw` 切换、首分叉行精确高亮、响应文本与工具调用复盘抽屉）/ `McpAuditView`（Server 占用条、僵尸工具清单、手动归组）/ `GuardrailPanel`（规则三态、Profile、自定义单价补录、`.mcp.json` 导入、纯内存隐私模式、安装 CLI 到 PATH）。
- **验收标准**：`pnpm typecheck && pnpm test && pnpm build` 全绿；用 `neji start --ui` 在本机浏览器验证完整交互与实时红柱→绿柱跳变无报错。

### M6 · Tauri 2 macOS 原生菜单栏壳与端到端收尾验收
- **核心交付**：
  1. 实现 `src-tauri`：集成 `neji-core`、启动检测已有 `neji start` 控制面防冲突、关闭主窗口后菜单栏后台保活；
  2. 实现 `tray.rs`：顶部菜单栏动态健康状态指示 + 实时数字（今日花费 / 命中率切换）、点击贴顶精准弹出/失焦收起 Popover、触发告警/熔断时推送 macOS 本地通知；
  3. 编写 `scripts/demo-agent-traffic.mjs`（对接内置 Mock 或真实 API）：复现 15 秒核心演示（前 2 轮工具排序漂移/时间戳红柱跳动 → Popover 点开直指打穿位置 → 一键开启无损稳缓存后下一轮绿柱命中、单轮费用断崖下降）；
  4. 全套验证门禁：`cargo test --workspace`、`cargo clippy --workspace --all-targets`、`pnpm typecheck && pnpm test && pnpm build`、`pnpm tauri build --debug` 实机打包验收。
- **验收标准**：所有 Rust 与前端测试、类型检查、Tauri `.app` 构建全绿；在真实启动的代理与 UI 上完成 15 秒演示闭环端到端实跑。
