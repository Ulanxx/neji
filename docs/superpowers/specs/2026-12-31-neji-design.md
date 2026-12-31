# LLM 账单与 Prompt Cache 透视代理及熔断器（Neji）— 设计文档

- **日期**：2026-12-31
- **状态**：已定版（正式产品名：Neji，目录：`neji/`，Bundle ID：`cloud.zmzai.neji`）
- **体量定级**：独立新项目（Standalone Project）
- **命名寓意**：「Neji」（ねじ / 日向宁次）兼具“白眼透视字节流 + 点穴熔断止血 + 精密机械螺丝”三重意象，且为日语常用词，CLI 与桌面端均极简顺手（`neji start` / `neji run`）。

---

## 1. 背景与核心动机（Intent & Why）

在多轮工具调用（Agent Loop）场景下，自建 Agent（基于 Anthropic SDK、OpenAI SDK、Vercel AI SDK、LangGraph、Claude Agent SDK 等）每一轮都会重复发送庞大的 `tools` 定义、`system` 提示词与对话历史，输入 token 往往占总账单的 80%–95%。Prompt Caching 能把命中缓存的输入单价打折至 10%–50%，但缓存匹配依赖**严格的字节级前缀一致**：只要代码里出现一次无意识的 JSON key 排序漂移、动态时间戳写进了 `system` 第 3 行、MCP 工具动态乱序或漏打 `cache_control` 断点，整条前缀就会静默击穿——上游不报任何 4xx/5xx 错误，只会把单轮费用从 `$0.04` 悄悄拉高到 `$0.38`。更危险的是，开发调试中的 Agent 一旦陷入工具报错死循环，一夜即可烧干数百美元余额。

市面上已有 **WireLens for Mac**（`$34.99` 一次性买断，通用 HTTP 抓包代理，已内置 LLM 变更对比与缓存指标）及 **LiteLLM**（重型服务端多模型网关）。本产品不做通用 HTTPS MITM 抓包，也不做黑盒替用户换模型的生产路由网关，而是切入空白更深、ROI 更硬的定位：

**面向按 API Token 付费的自建 Agent 开发者与小团队的 macOS 原生菜单栏代理 + 无头 CLI 门禁**：
- 零根证书：改一行 `ANTHROPIC_BASE_URL` / `OPENAI_BASE_URL` 指向本地回环端口即可接管；
- 精确归因：按供应商真实前缀顺序定位**打穿缓存的精确字节/行号**，算出本轮多烧多少钱，并统计每个 MCP Server 注入却从未调用的「僵尸工具税」；
- **100% 无损主动护栏 + 熔断兜底**：在绝不篡改 Prompt 语义、绝不偷换模型的前提下，提供工具与 JSON Schema 确定性排序、Anthropic 断点安全补齐，以及会话/日预算与死循环熔断（默认观察告警，一键武装硬拦截）；
- **同引擎通吃桌面与 CI**：一套 Rust 核心同时驱动 macOS 菜单栏原生买断 App（目标定价 `$39–$49` 一次性买断）和零依赖单二进制 CLI（可接入本地测试与 CI 防缓存回退）。

---

## 2. 目标、非目标与反目标（Goals / Non-Goals / Anti-Goals）

### Goals（首版必须达成）
1. **免根证书透明反代与零卡顿流式转发**：单端口默认接管 Anthropic `/v1/messages`、OpenAI `/v1/chat/completions` 与 `/v1/responses`（并支持命名上游 Profile 适配 OpenRouter / 自建中转站）；SSE 流式字节边到边透传，代理额外延迟 `< 5ms`。
2. **零配置会话归簇与字节级 Prefix Diff**：无需修改业务代码，即可把并发多 Agent 请求准确归入对应会话线程；精确标出首次分叉的段、JSON Path 与行号，自动归因根因并严格区分「代码/格式击穿」「部分漏打断点」「冷启动 / TTL 自然过期 / 上游驱逐」。
3. **可信账本与可挽回浪费核算**：基于上游实际 `usage` 与内置/可覆盖模型价格表，拆出「实际花费」「缓存已省」「可挽回浪费」「护栏兜住省下」四口径，遇未收录模型优雅标记 `Unpriced` 不乱估。
4. **MCP Schema 膨胀体检**：拆解每个工具与 MCP Server 每轮必付的 Schema token 税，对照跨会话实际 `tool_use` / `tool_calls` 命中次数，标出高成本僵尸工具。
5. **100% 无损护栏与三态熔断**：
   - 无损稳缓存：保持 Anthropic 断点语义不破坏前提下的 `tools[]` 与 JSON Schema key 确定性排序；按需安全补齐 Anthropic `cache_control` 断点（严格守 4 断点上限、支持 Dry-Run 预览与 400 自动回退）；
   - 三态预算与死循环熔断（`off / warn / block`，**开箱默认 `warn` 零误杀**）：单会话上限、单日上限、连续重复工具调用死循环侦测，武装为 `block` 后本地返回对应协议标准 HTTP `429` 并支持一键临时放行。
6. **高辨识度 macOS 原生菜单栏体验（Tauri 2）**：顶部状态栏实时费用/健康状态 → 点击弹出实时红绿柱示波器 Popover（支持一键开启无损稳缓存、一键武装熔断、一键复制源码修复指令）→ 一键展开完整三栏分析主窗口。
7. **同仓产出零依赖无头 CLI**：支持无头启动代理、状态查询、报告导出，以及 `run` 命令把缓存命中率与成本阈值做成自动化测试 / CI 回归门禁。

### Non-Goals（首版明确不做）
- **不做整机 HTTPS MITM 抓包与根证书安装**：仅做显式 `BASE_URL` 本地反向代理，不与 WireLens / Proxyman 竞争通用网络调试。
- **不做黑盒改写 Prompt 自然语言**：不自动挪动或删除 `system` / `messages` 中的动态文本（如时间戳），此类问题只精准定位、算账并生成源码修复建议。
- **不做自动模型降级或意图分流路由**：不把用户的旗舰模型请求偷偷改发给便宜模型，避免隐蔽行为漂移，也不演变为线上高可用多模型网关。
- **不内置 MCP Client 主动拉起外部 MCP Server**：`.mcp.json` 仅做被动 JSON 解析，不执行外部命令或管理 MCP 鉴权子进程。
- **不做云端账户、团队同步与在线支付/授权服务器**：首版全本地零遥测运行，未来买断 License 校验仅预留清晰模块边界。
- **不在首版原生适配 Gemini / Bedrock / Vertex 专有协议**：通过 `ProviderAdapter` 抽象预留扩展点，二期按需补齐。

### Anti-Goals（哪怕跑通也算失败）
- **破坏上游请求或反手破坏已有缓存**：任何护栏改写引发上游 `400 Bad Request`、排序移动了用户的 `cache_control` 断点导致原本缓存失效、或因缓冲整段 SSE 造成首字卡顿，均属严重事故。
- **用户 API Key 落盘或泄露**：`Authorization`、`x-api-key` 等鉴权头只做内存态单次透传，绝不写入 SQLite、日志或前端状态。
- **制造假红柱或误杀正常调试流量**：把冷启动、低于最低缓存门槛、超过 TTL 过期、上游节点分片驱逐误算为「代码浪费」，或刚接入排查时间戳 Bug 就被默认 `429` 强行打断，会直接摧毁开发者信任。
- **桌面 App 与 CLI 逻辑割裂**：两者必须共享同一份 `crates/core`、同一套配置 schema 与可互通的本地控制面/存储约定。

---

## 3. 约束条件（Constraints）

- **纯本地、零遥测**：全部 Prompt、响应与统计仅留在用户本机；代理与控制面默认仅监听回环地址/本机 UDS。
- **现有资产与工具链对齐**：沿用 `zmzai-cloud/zheye` 已验证的工程栈——Rust + Cargo Workspace + Tauri 2 + `rusqlite (bundled)` + Vite + React 19 + TypeScript + Zustand；计费口径与 OpenAI Responses 兼容经验参考 `zmzai-cloud/relay`。
- **双语边界**：代码注释与内部设计文档使用简体中文；对外产品 UI、菜单栏与 CLI 默认英文（面向海外 X 开发者社区），支持一键切换简体中文。
- **核心演示闭环**：成品必须真实支撑 15 秒核心演示——菜单栏红柱跳动 → 点开 Popover 直指打穿缓存的精确位置与多烧金额 → 开启无损稳缓存（或应用源码修复）后下一轮变绿，单轮费用从 `$0.38` 级降至 `$0.04` 级。

---

## 4. 技术路线对比与选型（Approaches）

立项阶段对比了三条可行实现路径（已提前排除体积沉重的 Electron 方案及依赖 MongoDB 的 Next.js 网关方案）：

| 方案 | 核心架构 | 优势 | 代价与取舍 |
| --- | --- | --- | --- |
| **方案 1**：Rust 无头引擎 + 单二进制 CLI + 内嵌 Web 示波器（v0.2 再套 Tauri 2 菜单栏） | `crates/core` + `crates/cli` + 静态前端；验证达标后再补 `src-tauri` 菜单栏壳 | 前期沉没成本最低，最快验证真实抓钱能力与 CI 门禁；核心引擎零重写 | v0.1 只能在浏览器看示波器，无法第一时间呈现 macOS 顶部菜单栏原生交互与 15 秒 X 核心演示 |
| **方案 2（已选定）**：同仓一步到位做 Tauri 2 macOS 原生菜单栏 App + 同步产出无头 CLI | 同一 Cargo Workspace 下并行产出 `crates/core`、`crates/cli` 与 `src-tauri`（菜单栏 Tray + Popover + 主窗口），共享 React 前端 | 首版即达成完整商品形态与 X 演示冲击力；底层核心引擎与无头 CLI 天然解耦，兼顾个人菜单栏买断与团队测试/CI 门禁 | 首版需额外投入约 3–5 天打磨 macOS Tray 动态渲染、Popover 窗口定位与后台代理生命周期 |
| **方案 3**：Node/TypeScript 本地代理 + `npx` 极速验证版 | 纯 TS HTTP/SSE 代理 + 本地前端 | `npx` 零安装试用阻力最小，2–3 天可跑通首版 | 后续切入 Tauri 2 原生买断版需用 Rust 重写代理层或携带沉重 Node Sidecar |

**选型结论**：选定 **方案 2**。借助既有的 Tauri 2 + Rust 打包基建，直接以完整 macOS 原生菜单栏形态切入，同时把全部代理、Diff、护栏与存储收拢进零 GUI 依赖的 `crates/neji-core`，同步交付无头 CLI。

---

## 5. 产品与系统设计（What's Decided）

### 5.1 总体架构与跨进程控制面

```text
┌─────────────────────────────────────────────────────────────────────────┐
│  用户自建 Agent / SDK / 测试脚本                                         │
│  ANTHROPIC_BASE_URL=http://127.0.0.1:4318                               │
│  OPENAI_BASE_URL=http://127.0.0.1:4318/v1                               │
└──────────────────────────────────┬──────────────────────────────────────┘
                                   │ HTTP/1.1 (本地回环, 免根证书)
                                   ▼
┌─────────────────────────────────────────────────────────────────────────┐
│  crates/core (零 GUI 依赖 Rust 引擎)                                    │
│  ├─ proxy: axum 本地反向代理 + 上游连接池 + SSE 零缓冲 Byte Tee          │
│  ├─ control: 极简本地控制面 (UDS/127.0.0.1 + runtime.json + token)      │
│  ├─ protocol: ProviderAdapter (Anthropic Messages / OpenAI Chat & Resp) │
│  ├─ guardrail: 无损稳缓存 (断点安全排序/自动断点) + 三态预算/死循环熔断  │
│  ├─ session: 前缀指纹会话归簇 (显式 Header + 零配置自动续链)              │
│  ├─ diff: 双轨 (raw/sent) 协议顺序展开 + 字节/行级首次分叉 + 根因分类    │
│  ├─ mcp_audit: 命名空间聚类 + .mcp.json 被动解析/手动归组 + 僵尸工具税   │
│  ├─ pricing: 模型单价表 (Option<f64> 支持 Unpriced) + 四口径账本         │
│  ├─ storage: rusqlite (bundled, WAL) + SHA256 内容寻址压缩块存储         │
│  └─ event_bus: tokio broadcast 实时事件流                               │
└──────────────┬────────────────────────────────────────┬─────────────────┘
               │ 直接内嵌调用                            │ 直接内嵌调用
               ▼                                        ▼
┌──────────────────────────────┐       ┌──────────────────────────────────┐
│  src-tauri (macOS 原生壳)     │       │  crates/cli (无头单二进制)        │
│  • 顶部 Tray 实时费用/红绿灯   │       │  • neji start                    │
│  • 420×540 Popover 示波器    │       │  • neji run -- <cmd> (CI)        │
│  • 完整三栏分析主窗口         │       │  • neji report / status          │
│  • IPC Commands + Event 推送 │       │  • 可选 --ui 本地受保护 Web 面板  │
└──────────────┬───────────────┘       └────────────────┬─────────────────┘
               │          统一 UiTransport 抽象          │
               └───────────────────┬────────────────────┘
                                   ▼
                    ┌──────────────────────────────┐
                    │  src/ (Vite + React 19 UI)   │
                    │  • Popover 示波器视图         │
                    │  • Main 三栏分析台视图        │
                    └──────────────────────────────┘
```

**跨进程拓扑与单常驻主代理约定** *(架构裁定)*：
- 常驻代理实例（菜单栏 App 或 `neji start`）在启动时检查数据目录中的 `runtime.json`（含 `pid`、`proxy_addr`、`control_endpoint`、`control_token`、`ephemeral`、`started_at`）：
  - 若已有同数据目录的存活常驻代理，新启动的 `neji start` 默认提示复用已有实例（如需并行运行，须显式指定独立 `--port` 与 `--db`）；若桌面 App 启动时发现已有无头 `neji start` 在运行，桌面 App 可直接附着其控制面（只读观测 + 控制）或提示接管，避免双代理争抢端口与双写日预算。
- **本地控制面**：运行中的代理暴露受 `control_token` 保护（或仅限本机用户 `0600` 权限 Unix Domain Socket）的极简控制面：`GET /status`（返回端口、护栏三态、今日汇总、临时放行额度与熔断状态，**即使处于纯内存 Ephemeral 模式也能精确返回**）、`POST /override`（临时放行/调额）与 `GET /events`（SSE 实时事件流）。`neji status` 优先走控制面查询。

### 5.2 路由协议、鉴权、流式转发与响应留存

1. **零配置自动路由（默认端口 `127.0.0.1:4318`，可配）**：
   - `POST /v1/messages`（及 `/v1/messages/count_tokens`）→ 识别为 `anthropic`，转发至默认上游 `https://api.anthropic.com`；
   - `POST /v1/chat/completions`（兼容 `/chat/completions`）→ 识别为 `openai-chat`，转发至默认上游 `https://api.openai.com`；
   - `POST /v1/responses`（兼容 `/responses`）→ 识别为 `openai-responses`，转发至默认上游 `https://api.openai.com`；
   - **命名上游 Profile** *(架构裁定：线协议与缓存方言解耦)*：`POST /u/<profile>/...` 映射到 `{ upstream_base_url, wire_protocol: "anthropic" | "openai-chat" | "openai-responses", cache_dialect: "auto" | "anthropic" | "openai" | "generic" }`。首版将「自动断点补齐」限定在原生 `anthropic` 线协议，对走 `openai-chat` 线协议访问 OpenRouter / 自建 Relay 的多模型流量提供完整字节级 Prefix Diff、确定性工具/Schema 排序、用量/费用核算与熔断，**绝不向第三方非标准端点注入非标字段**；
   - **非推理端点透明透传**：如 `GET /v1/models`、`POST /v1/embeddings` 等按路由归属直接转发，不做分析、不拦截。
2. **鉴权与隐私**：
   - 入站 `Authorization`、`x-api-key`、`anthropic-version`、`anthropic-beta`、`openai-organization` 等业务头原样透传上游；
   - 落盘与广播前强制脱敏移除全部鉴权与 Cookie 头，**绝不持久化任何 API Key**。
3. **SSE 无缓冲分流（Zero-Buffering Tee）与结构化响应留存（已拍板：3A）**：
   - 流式响应每个字节块到达后立即写回下游客户端，旁路送入增量 SSE 解析器，提取：
     - `usage`（含 Anthropic 5m/1h `cache_creation` 分项与 `cache_read_input_tokens`；OpenAI `prompt_tokens_details.cached_tokens` / `input_tokens_details.cached_tokens`）与 `stop_reason`；
     - **结构化响应项重组**：组装模型回复文本块与完整的 `tool_use` / `tool_calls` / `function_call`（含 `call_id`、工具名与完整入参 JSON），经 `flate2` 压缩留存（同样严格受「纯内存不落盘隐私模式」与 14 天清理管控），用于主窗口复盘死循环现场及支撑 OpenAI `/v1/responses` 的 `previous_response_id` 链式上下文回溯。
   - *工程裁定（OpenAI Chat 流式用量补全）*：对 `stream: true` 且未显式设 `stream_options.include_usage: false` 的 OpenAI Chat 请求自动补充 `stream_options.include_usage = true`；若第三方兼容上游返回 `400`，自动用原始请求体透明重发一次并记住该 Profile 降级标记。

### 5.3 会话归簇、双轨 Prefix Diff、根因分类与四口径计费

1. **双轨会话归簇**：
   - **显式轨道**：优先识别请求头 `x-neji-session`、OpenAI `prompt_cache_key` 或 OpenAI Responses `previous_response_id` 链（通过本地留存的响应项与前轮 `input` 还原完整历史上下文）；
   - **零配置隐式轨道**：在最近 30 分钟活跃的同 `(provider, model, profile)` 会话池中，比对 `(system 骨架, messages[0..k])` 块哈希匹配度；即使 `tools` 或 `system` 发生微变，只要前序历史消息高度重合，仍准确续接到原会话。无任何重合时创建新会话，首轮归类为 `cold_start`。
   - *跨会话首轮命中处理（架构裁定）*：新会话第 1 轮若上游实际返回 `cache_read > 0`（如并行子 Agent 共享同一份 `tools+system`），标记为 `cold_start` 并展示「复用全局缓存已省 `$X`」；若 `cache_read == 0`，严格维持 `cold_start` 绝不报红柱浪费（仅当内存态同不可逆 Auth 短摘要在 5 分钟内观测到相同 `tools+system` 发生排序抖动时，给一条非红柱弱提示）。
2. **协议真实前缀顺序与双轨比对** *(架构裁定)*：
   - 严格按供应商真实前缀顺序展开：Anthropic 为 `tools[] → system[] → messages[]`（附断点元数据）；OpenAI Chat 为 `tools[] → messages[]`；OpenAI Responses 为 `tools[] → instructions → input[]`；
   - **双轨比对（`raw` 与 `sent`）**：当无损稳缓存关闭时 `raw == sent`；开启护栏改写时，每轮同时记录入站 `raw` 块引用与发往上游的 `sent` 块引用，执行两套比对：
     - 对 `sent` 核算真实上游缓存命中（绿柱表现）与残留浪费；
     - 对 `raw` 检测源码本身是否仍在抖动，若 `raw` 本应 Miss 但 `sent` 命中，则算出**「本轮护栏兜住省下金额 `prevented_waste_usd`」**，并在 UI 提示源码隐患（供上线脱离代理前修复）；CI `--fail-on-stabilizable-miss` 始终校验入站 `raw`。
3. **字节/行级首次分叉定位（First-Divergence Diff）**：
   - 将本轮与 `parent_turn` 逐段比对，输出精确首个分叉点：`section`、`item_index`、`json_path`、`line_no`、`before_excerpt`、`after_excerpt` 及分叉点后连带击穿的后缀预估 token 规模。
4. **10 类 `CacheStatus`（严格区分真故障与非代码因素）**：
   - `cold_start`（灰）：会话第 1 轮或总输入低于供应商缓存最低门槛（Anthropic 按模型 1024/2048/4096 tokens，OpenAI 1024 tokens）——**不计浪费**；
   - `hit`（绿）：实际缓存读取达到整段稳定公共前缀的预期占比（默认 `>= 80%`）；
   - `miss_missing_breakpoint`（红，仅 Anthropic）：前序稳定且超门槛，但请求完全未带有效 `cache_control` 断点（`cache_read == 0 && cache_creation == 0`）→ **可一键无损修复**；
   - `miss_partial_breakpoint`（红，仅 Anthropic，*架构裁定新增*）：用户已给 `tools`/`system` 打了部分断点（`cache_read > 0`），但漏掉对不断增长的多轮 `messages` 历史打滑动断点，导致大段稳定公共历史前缀未命中缓存 → 按**整段稳定公共前缀**与实际 `cache_read` 的差额计入 `wasted_miss_usd`，标注**可一键无损修复**；
   - `miss_key_or_tool_order`（红）：工具顺序或 JSON Schema key 排序变化，AST 语义完全等价 → **可一键无损修复**；
   - `miss_dynamic_token`（红）：首次分叉处命中时间戳（ISO-8601 / Unix / 常见日期时间）、UUID、RequestID 或递增计数模式 → 标出行号并生成源码修复指令；
   - `miss_tool_schema_drift`（红）：工具被增删或 description/schema 发生实质修改（点名具体工具）；
   - `miss_history_mutated`（红）：既有历史消息被修改、重排或中部截断（破坏 append-only）；
   - `miss_ttl_expired`（橙，非代码 Bug）：前后前缀字节 100% 一致，但距上一轮间隔超出 TTL（默认 5m，或显式 1h）导致自然过期——**不计浪费、不卡 CI**，若高频发生在 5–60 分钟区间提示评估 1h TTL；
   - `miss_upstream_evicted`（橙，非代码 Bug，*架构裁定新增*）：前缀字节 100% 一致且未超 TTL，但上游因节点分片或负载驱逐返回远低于预期的 `cache_read`——**不计入代码浪费 `wasted_miss_usd`、不卡断 CI `--max-miss-rate`**，对 OpenAI 提示补充 `prompt_cache_key`；
   - `miss_other`（红）：其他前缀实质文本改动，高亮精确首分叉行。
5. **四口径计费、保守浪费估算与 `Unpriced` 降级** *(架构裁定)*：
   - 所有金额字段类型均为 `Option<f64>`。内置价格表未收录的模型（新发布模型、微调模型、私有 Relay 别名）标记为 **`Unpriced`**——其余 Prefix Diff、缓存命中率、MCP Token 税、死循环检测 100% 照常工作，绝不拍脑袋编造单价误触金额熔断；UI 顶栏提供一键为该模型补录自定义单价（写入本地价格覆盖表并即时回算显示）。
   - 已定价模型按以下四口径严格核算：
     - **`actual_cost_usd`**：严格按上游真实 `usage` 结算（含 Anthropic 5m `1.25x` / 1h `2x` 写与 `0.1x` 读，及 OpenAI `cached_tokens` 折扣）；
     - **`saved_by_cache_usd`**：`cache_read_tokens × (base_input_price - cache_read_price)`；
     - **`wasted_miss_usd`**：仅对可避免代码/配置类 Miss（`miss_missing_breakpoint`、`miss_partial_breakpoint`、`miss_key_or_tool_order`、`miss_dynamic_token`、`miss_tool_schema_drift`、`miss_history_mutated`）按 `max(0, expected_cacheable_prefix_tokens - actual_cache_read_tokens) × (actual_miss_unit_price - cache_read_price)` 取保守下界；
     - **`prevented_waste_usd`**：护栏开启时，因 `raw` 本应 Miss 但 `sent` 实际命中而由护栏兜住省下的金额（与 Dry-Run 独立预估字段 `simulated_savings_usd` 严格分离，绝不重复记账）。

### 5.4 MCP Schema 膨胀体检（已拍板：2A）

- 提取每轮 `tools[]` 定义，逐工具计算字节数与估算 token 数。
- **两级零风险归属聚类（被动解析 + 手动兜底）**：
  1. 自动按主流 MCP 命名空间规则聚类（`mcp__<server>__<tool>`、`<server>__<tool>`、`<server>.<tool>`、`<server>/<tool>` 及共享前缀簇），并支持导入或监听项目 `.mcp.json` **被动读取 Server 名称列表**以提升前缀匹配准确度（**不启动任何外部 MCP 进程，不做 `tools/list` 主动探测**）；
  2. 对业务代码剥离前缀后的裸工具，默认归入 `(unscoped)`，支持用户在 UI 一键手动归组到指定 Server 名称并持久化为本地映射规则。
- **僵尸工具税（Zombie Tool Tax）**：结合响应流解析出的真实 `tool_use` / `tool_calls` / `function_call` 命中次数，按会话与时间窗（今日 / 7 天）聚合每个 Server 及单工具的「单次定义 token」「注入轮数」「累计 Schema 成本（美元）」「实际调用次数」。对 `times_invoked == 0 && turns_injected >= 3` 的高耗工具自动标红，一键生成精简建议。

### 5.5 100% 无损主动护栏与三态熔断器（已拍板：1A）

所有护栏均可独立开关、可按 Profile 生效，且每次介入在 UI 清晰留痕：

1. **无损稳缓存（Lossless Cache Stabilizer）**：
   - **断点安全的工具与 JSON Schema 确定性规范化** *(架构裁定安全不变量)*：
     - 递归按字典序重排每个 tool schema 内的 JSON Object keys（严格保持数组顺序与字面值不变，100% 语义等价）；
     - 对 `tools[]` 数组按 `name` 排序时，严格保护 Anthropic 已有 `cache_control` 意图：
       - 若 `tools[]` 无任何 `cache_control`：整体按 `name` 字典序稳定排序；
       - 若仅原最后一项带 `cache_control`（标准「缓存全部 tools」写法）：先提取该 `cache_control`，整体按 `name` 排序后，再将**原 `cache_control` 原封不动挂回新最后一项**；
       - 若数组中间存在用户显式分段断点：仅在各断点区间内部按 `name` 排序，绝不跨断点移动工具。
   - **Anthropic `cache_control` 安全自动补齐**（独立开关，默认关闭，支持 Dry-Run 输出独立 `simulated_savings_usd`）：
     - 仅在原生 `anthropic` 线协议、总输入估计超过模型最低缓存门槛且现有断点数 `< 4` 时执行；
     - 不覆盖用户已有断点与 TTL，按优先级在「末尾 tool」「末尾 system block」「倒数第 2 条历史消息末尾 block」补齐 `{"type": "ephemeral"}`（严格不超 4 断点上限）；
     - **故障回退**：若上游对补齐后的请求返回 `400`，立即以原始请求体透明重发一次并记录告警，绝不卡死开发。
2. **三态预算与死循环熔断器（`off / warn / block`，默认开箱 `warn`）**：
   - **开箱默认态（已拍板：1A）**：首次安装启动时，全部熔断规则默认处于 **`warn`（仅视觉/通知告警，零业务拦截）**，保证开发者首次接入和真实试跑 100% 零误杀；Popover 提供明显的一键总开关可随时武装为 **`block`（硬熔断）**。
   - **三类可硬熔断规则**：
     1. 单会话花费上限（默认阈值 `$5.00`，仅对已定价模型生效）；
     2. 单日非 CI 累计花费上限（默认阈值 `$25.00`）；
     3. **重复工具死循环侦测**：同一会话连续 `N` 轮（默认 `N=5`）发出完全相同的工具调用指纹（相同 `tool_name` + 相同规范化入参，或同一工具连续返回报错并重复原样重试）。
   - **独立持续失血告警（非熔断）** *(架构裁定解耦)*：「连续 `N` 轮发生全额可避免 Cache Miss 且上下文单调膨胀」作为独立高危持续失血告警展示在菜单栏与 Popover，**绝不触发 `429` 硬拦截，也不触发 CI `--fail-on-loop`**，避免误杀正在排查时间戳破缓存 Bug 的正常 Agent。
   - **`block` 态拦截与恢复**：触发硬熔断时在本地直接拦截（零上游费用），按协议返回标准格式 HTTP `429 Too Many Requests`（附 `X-Neji-Tripped: <rule_id>` 头与可读说明）；顶部菜单栏转橙/红并弹 macOS 通知；Popover 提供**「单次放行（+1 轮）」**与**「临时提高本会话上限（+$5）」**按钮。

### 5.6 macOS 菜单栏原生交互（Tauri 2）与主窗口

- **菜单栏常驻图标（Tray）**：展示实时健康态（绿=健康、红=发生可避免 Cache Miss、橙=告警或熔断待处理）+ 实时数字（今日花费或最近命中率，偏好可切）；关闭主窗口后代理继续在菜单栏常驻，仅点击「Quit」才停止代理。
- **Popover 示波器（约 `420×540`，点击 Tray 贴顶弹出）**：
  - 顶栏：监听地址（`127.0.0.1:4318`）、一键复制 `export ANTHROPIC_BASE_URL=...` / `OPENAI_BASE_URL=...`、今日核心数字（实付 / 已省 / 可挽回浪费）；
  - **实时示波器条**：最近 20 轮请求的柱状波形（高度=单轮花费，绿=缓存命中，红=可避免 Miss 浪费，橙=TTL/上游驱逐，灰=冷启动），悬停看单轮费用对比，点击任意红柱直达精确 Diff；
  - **最新根因卡**：一眼展示最近一次打穿缓存的原因、位置、多烧金额（或护栏刚兜住的金额），直接配**「一键开启无损稳缓存」**开关或**「Copy Fix Prompt」**按钮；
  - 底部快捷栏：无损稳缓存开关、熔断模式切换（`Warn` ↔ `Block` 武装保险栓）、以及「Open Inspector」展开完整主窗。
- **完整三栏分析主窗口（参考 `zmzai-tome` macOS Overlay Titlebar 质感）**：
  - **左栏**：会话列表（模型、轮数、花费、`Unpriced` 标记、缓存命中率微条、告警/熔断徽标）与筛选；
  - **中栏**：切换 **Prefix Diff 透视**（支持切换查看 `Sent` / `Raw`、绿色折叠已命中前缀 + 红色精确高亮首次分叉行 + 响应/工具调用复盘抽屉 + 一键 Copy Fix Prompt）与 **MCP Schema 体检台**（Server 占比条 + 僵尸工具清单 + 手动归组操作）；
  - **右栏 / 设置**：护栏与熔断规则（逐条 `off/warn/block` 与阈值）、命名上游 Profile、内置单价表与自定义单价补录、`.mcp.json` 导入列表、纯内存隐私模式与清理策略、一键安装 `neji` CLI 到 PATH。

### 5.7 无头 CLI 与测试/CI 门禁

同一套 `crates/neji-core` 编译出独立单二进制 CLI `neji`：
- `neji start [--port 4318] [--stabilize] [--auto-breakpoints] [--guard-mode warn|block] [--session-cap <usd>] [--daily-cap <usd>] [--db <path>] [--ui]`：启动无头代理（`--ui` 可选在回环端口开启带随机 session token 保护的同套 Web 面板）。
- `neji run [门禁选项] -- <command...>`：
  - 启动临时随机端口代理；**自动继承宿主终端已有的 `ANTHROPIC_BASE_URL` / `OPENAI_BASE_URL` 作为上游串联**（内置回环地址防自环检测；支持 `--profile` 显式覆盖），并向子进程注入临时代理地址；
  - **默认写入隔离临时库**（不污染日常今日账单与日熔断额度；加 `--persist` 时打 `source='ci_run'` 标签写入共享库，仍不计入日常 `daily-cap`）；
  - 运行完毕输出结构化缓存体检摘要，并按阈值返回非零退出码用于 CI 卡点：
    - `--max-miss-rate <0..1>`（仅统计可避免代码/配置 Miss，排除 `cold_start`、`miss_ttl_expired` 与 `miss_upstream_evicted`）
    - `--max-cost <usd>`（本次运行总花费上限；若含 `Unpriced` 模型需在摘要明示）
    - `--fail-on-stabilizable-miss`（始终检验入站 `raw` 请求，存在排序/断点问题即失败）
    - `--fail-on-loop`（触发重复工具调用死循环特征即失败）
- `neji report <session-id> [--format json|md|fix-prompt]`：导出单会话诊断单或给 Coding Agent 的修复指令。
- `neji status`：通过本地控制面输出运行中代理端口、模式（含 Ephemeral 态）、护栏三态、放行额度与今日统计。

### 5.8 本地存储、内容寻址去重与隐私生命周期

- **数据库**：`rusqlite (bundled)` 开启 WAL 模式；macOS 下菜单栏 App 与 `neji start` 默认共享同一数据目录（`~/Library/Application Support/cloud.zmzai.neji/data.db`）。
- **内容寻址压缩块存储（Content-Addressed Blobs）**：将请求侧 `tools`、`system`、单条 `message`（同时保留 `raw_refs` 与 `sent_refs`）及响应侧结构化输出块均按 `SHA-256` 去重并经 `flate2` 压缩入库——多轮长上下文重复发送 50 次同一份 30k token 系统提示词，磁盘上仅存 1 份。
- **数据生命周期与纯内存隐私模式**：默认保留最近 14 天或上限 500MB 自动滚动清理；提供一键清空与**「纯内存不落盘隐私模式（Ephemeral Mode）」**，开启后全部会话与响应仅驻留内存，重启即彻底销毁。

---

## 6. 留给实现者决定的事项（What's Left to the Builder）

以下工程实现细节交由实现者在实施计划与编码阶段合理定夺：
- 具体 Rust HTTP 栈组合（如 `axum 0.8` + `reqwest 0.12` + `tower` 或直接基于 `hyper 1.x`）与内部错误类型组织。
- 精确的 token 估算器选型（如轻量 BPE crate 或按字符/JSON 结构的快速确定性估算，只需保证与上游实际 `usage` 差异仅用于门槛预判和单工具占比拆分，账单金额始终以上游真实 `usage` 为准）。
- macOS Tray 动态图标绘制方式（模板图标 + 状态文字，或动态生成 Retina PNG 状态微柱）与 Popover 贴靠 Tray 坐标的 `objc2` / Tauri 2 实现细节。
- 模型默认价格表的 JSON 内嵌格式、带日期后缀模型名匹配规则（如 `claude-sonnet-4-5-20250929`）与热重载方式。
- 前端 CSS / 主题细节与组件库选型（只需维持高对比精密仪器视觉美学，对齐 15 秒演示的直观辨识度）。
- 仓库内测试体系组织（含本地 Mock 上游服务，用于端到端自动化验证 Anthropic/OpenAI SSE 零缓冲转发、双轨 Prefix Diff 定位、断点安全无损稳缓存与 429 熔断）。

---

## 7. 验收与验证闭环（对应待办核心验证项）

完成首版可运行产物后，优先用以下 3 项真实验收：
1. **端到端 Mock + 真实 API 回归验证**：覆盖 Anthropic `/v1/messages`（流式/非流式、4 断点上限、断点安全排序修复后真实 `cache_read_input_tokens` 跃升）、OpenAI `/v1/chat/completions` 与 `/v1/responses`（含 `previous_response_id` 链）、以及武装 `block` 态后重复工具死循环触发本地 `429` 拦截。
2. **5 位真实月账单 `>$100` 开发者试跑**：接上他们的真实自建 Agent（仅改一行 `BASE_URL`，开箱默认 `warn` 零打断），实测能否当场揪出至少 1 处可省 `>20%` 费用的 Cache Miss 或僵尸 MCP Schema，且零破坏业务请求。
3. **录制 15 秒 X 核心演示**：真实运行一段带排序漂移/时间戳的 Agent 脚本 → 顶部菜单栏红柱跳动 → 点开 Popover 定位精确打穿行 → 一键开启无损稳缓存后下一轮绿柱命中、单轮成本断崖下降。
