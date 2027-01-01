# Neji

[![Neji CI](https://github.com/Ulanxx/neji/actions/workflows/ci.yml/badge.svg)](https://github.com/Ulanxx/neji/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-green.svg)](LICENSE)

**Local LLM Prompt Cache Prefix Diff, MCP Schema Tax Auditor & Circuit Breaker Proxy for macOS + CLI.**

Point your agent SDK (`ANTHROPIC_BASE_URL` / `OPENAI_BASE_URL`) at `127.0.0.1:4318` with **zero root certificates** and **zero semantic prompt mutation**.

<p align="center">
  <img src="docs/assets/inspector-prefix-diff.png" alt="Neji Prefix Diff Inspector" width="100%" />
</p>

<table>
  <tr>
    <td width="34%" align="center">
      <img src="docs/assets/popover-oscilloscope.png" alt="Neji Menu Bar Oscilloscope Popover" width="100%" /><br/>
      <sub><b>macOS Menu Bar Oscilloscope (420×540)</b></sub>
    </td>
    <td width="66%" align="center">
      <img src="docs/assets/inspector-mcp-audit.png" alt="Neji MCP Schema Tax Auditor" width="100%" /><br/>
      <sub><b>MCP Schema Tax &amp; Zombie Tool Audit</b></sub>
    </td>
  </tr>
</table>

---

## Why Neji?

- **Byte & Line-Level Cache Miss Attribution**: Expands prefixes in true provider order (`tools → system → messages`), pinpoints the exact JSON path and line number where prompt caching broke, distinguishes real code bugs from cold starts / TTL expiry / upstream shard eviction, and computes exact USD wasted per turn.
- **MCP Schema Tax Audit**: Groups tools by MCP server (auto-namespace + passive `.mcp.json` parsing + manual regrouping — never spawns external MCP servers) and highlights zombie tools injected every turn with zero `tool_use` invocations.
- **100% Lossless Guardrails & Three-State Circuit Breaker**:
  - Breakpoint-safe deterministic `tools[]` sorting & canonical JSON Schema key sorting (preserves trailing/section Anthropic `cache_control` anchors);
  - Optional Anthropic `cache_control` auto-breakpoints (strict 4-breakpoint cap, Dry-Run savings simulation, transparent 400 fallback);
  - `off / warn / block` (defaults to `warn` out of the box so first-run debugging is never interrupted) for session budget cap, daily budget cap, and identical repeated tool-call loop protection returning protocol-standard HTTP `429` (`X-Neji-Tripped`).
- **One Rust Engine, Two Surfaces**: Native macOS menu bar oscilloscope + Inspector (Tauri 2) and zero-dependency headless CLI (`neji start` / `neji run` CI gate / `neji report` / `neji status`).

---

## Install

Download prebuilt binaries from [GitHub Releases](https://github.com/Ulanxx/neji/releases/latest):

- **macOS Desktop App (Apple Silicon)**: `Neji-macOS-arm64.dmg`
- **macOS CLI (Apple Silicon / Intel)**: `neji-aarch64-apple-darwin.tar.gz` / `neji-x86_64-apple-darwin.tar.gz`
- **Linux CLI (`x86_64`)**: `neji-x86_64-unknown-linux-gnu.tar.gz`

```bash
# Example: install CLI on macOS Apple Silicon (verify against SHA256SUMS.txt)
curl -fsSL https://github.com/Ulanxx/neji/releases/latest/download/neji-aarch64-apple-darwin.tar.gz | tar -xz
sudo mv neji /usr/local/bin/neji
```

> **macOS Gatekeeper note**: Prebuilt macOS binaries are currently ad-hoc signed; on first launch right-click **Neji.app → Open** (or run `xattr -cr /Applications/Neji.app`). A Homebrew formula is included in [packaging/homebrew/neji.rb](packaging/homebrew/neji.rb).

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

Wrap any agent evaluation or integration test command in an isolated ephemeral proxy (automatically chains existing `ANTHROPIC_BASE_URL` / `OPENAI_BASE_URL` with self-loop protection and keeps CI out of your daily budget):

```bash
neji run \
  --max-miss-rate 0.10 \
  --max-cost 2.00 \
  --fail-on-stabilizable-miss \
  --fail-on-loop \
  -- pytest tests/agent_e2e.py
```

---

## 15-Second Demo Simulation (Zero API Cost)

Reproduce the classic tool-order drift cache miss (`$0.36` red bar → enable Lossless Stabilizer → `$0.035` green hit) locally:

```bash
# Terminal 1: deterministic local mock Anthropic upstream
node scripts/demo-agent-traffic.mjs --mode mock-server --port 19191

# Terminal 2: verify CI gate catches inbound tool-order drift (exit code 3)
ANTHROPIC_BASE_URL=http://127.0.0.1:19191 \
  cargo run -p neji-cli -- run --fail-on-stabilizable-miss -- \
  node scripts/demo-agent-traffic.mjs --mode client-only

# Terminal 2 (stabilized): lossless stabilizer turns upstream green (exit code 0)
ANTHROPIC_BASE_URL=http://127.0.0.1:19191 \
  cargo run -p neji-cli -- run --stabilize --max-miss-rate 0.10 -- \
  node scripts/demo-agent-traffic.mjs --mode client-only
```

---

## Development & Release

```bash
pnpm install
pnpm typecheck && pnpm test && pnpm build
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
node scripts/e2e-verify.mjs
pnpm tauri dev          # macOS menu bar + inspector dev mode
pnpm tauri build        # build native macOS .app / .dmg bundle
```

Release, Apple Developer ID notarization, and Homebrew formula instructions live in [RELEASING.md](RELEASING.md) and [packaging/homebrew/neji.rb](packaging/homebrew/neji.rb).

---

## 中文简介

**Neji（ねじ）** 是面向按 API Token 付费的自建 Agent 开发者与小团队的本地 Prompt Cache 透视代理与熔断器：

- 免装 HTTPS 根证书，改一行 `ANTHROPIC_BASE_URL` / `OPENAI_BASE_URL` 即可零延迟 SSE 透传接管；
- 按协议真实顺序（`tools → system → messages`）精准定位打穿缓存的字节与行号，区分冷启动、TTL 自然过期、上游分片驱逐与真实代码故障，杜绝假红柱；
- 统计各 MCP Server 注入但从未被调用的「僵尸工具税」；
- 坚持 **100% 无损护栏**（绝不篡改自然语言 Prompt、绝不偷换模型），开箱默认 `Warn` 零误杀，一键武装 `Block` 返回标准 `429` 拦截失控烧钱；
- 同一套 Rust 核心兼顾 macOS 菜单栏原生示波器与 `neji run` 无头 CI 缓存回归门禁。
