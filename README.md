# Neji

**Local LLM Prompt Cache Prefix Diff, MCP Schema Tax Auditor & Circuit Breaker Proxy for macOS + CLI.**

Point your agent SDK (`ANTHROPIC_BASE_URL` / `OPENAI_BASE_URL`) at `127.0.0.1:4318` with **zero root certificates** and **zero semantic prompt mutation**:

- **Byte/Line-Level Cache Miss Attribution**: Expands prefixes in true provider order (`tools → system → messages`), pinpoints the exact JSON path and line number where your prompt cache broke, and calculates real USD wasted per turn.
- **MCP Schema Tax Audit**: Groups tools by MCP server (auto-namespace + passive `.mcp.json` parsing + manual grouping) and flags zombie tools injected every turn with zero `tool_use` invocations.
- **100% Lossless Guardrails & Three-State Circuit Breaker**:
  - Breakpoint-safe deterministic `tools[]` sorting & canonical JSON Schema key sorting;
  - Optional Anthropic `cache_control` auto-breakpoints (max 4, Dry-Run simulation, auto-fallback on 400);
  - `off / warn / block` (defaults to `warn` out of the box) session cap, daily cap, and identical repeated tool-call loop protection returning protocol-standard HTTP `429` (`X-Neji-Tripped`).
- **One Rust Engine, Two Surfaces**: Native macOS menu bar oscilloscope + Inspector (Tauri 2) and zero-dependency headless CLI (`neji start` / `neji run` CI gate / `neji report` / `neji status`).

---

## Quick Start

```bash
# 1. Start headless proxy (+ optional local Web UI with random session token)
neji start --ui

# 2. Point any Anthropic / OpenAI / Agent SDK at Neji (no HTTPS MITM cert needed)
export ANTHROPIC_BASE_URL=http://127.0.0.1:4318
export OPENAI_BASE_URL=http://127.0.0.1:4318/v1

# 3. Inspect live status (even in --ephemeral memory-only mode)
neji status
neji report --format fix-prompt
```

### CI Regression Gate (`neji run`)

Wrap any agent evaluation or integration test command in an isolated ephemeral proxy (automatically chains existing `ANTHROPIC_BASE_URL` / `OPENAI_BASE_URL` with loop protection and keeps CI out of your daily budget):

```bash
neji run \
  --max-miss-rate 0.10 \
  --max-cost 2.00 \
  --fail-on-stabilizable-miss \
  --fail-on-loop \
  -- pytest tests/agent_e2e.py
```

---

## 15-Second Demo Simulation

Reproduce the classic tool-order drift cache miss (`$0.38` red bar → enable Lossless Stabilizer → `$0.035` green hit) locally with zero API spend:

```bash
# Terminal 1: local deterministic mock Anthropic upstream
node scripts/demo-agent-traffic.mjs --mode mock-server --port 19191

# Terminal 2: run CI gate test against drifting agent traffic
ANTHROPIC_BASE_URL=http://127.0.0.1:19191 \
  cargo run -p neji-cli -- run --fail-on-stabilizable-miss -- \
  node scripts/demo-agent-traffic.mjs --mode client-only
```

---

## Development

```bash
pnpm install
pnpm typecheck && pnpm test && pnpm build
cargo test --workspace
pnpm tauri dev          # macOS menu bar + inspector dev mode
pnpm tauri build        # build native macOS .app bundle
```

---

## 中文简介

**Neji（ねじ）** 是面向按 API Token 付费的自建 Agent 开发者与小团队的本地 Prompt Cache 透视代理与熔断器：

- 免装 HTTPS 根证书，改一行 `ANTHROPIC_BASE_URL` / `OPENAI_BASE_URL` 即可零延迟 SSE 透传接管；
- 按协议真实顺序（`tools → system → messages`）精准定位打穿缓存的字节与行号，区分冷启动、TTL 过期、上游驱逐与真实代码故障，杜绝假红柱；
- 统计各 MCP Server 注入但从未被调用的「僵尸工具税」；
- 坚持 **100% 无损护栏**（绝不篡改自然语言 Prompt、绝不偷换模型），开箱默认 `Warn` 零误杀，一键武装 `Block` 返回标准 `429` 拦截失控烧钱。
