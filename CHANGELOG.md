# Changelog

All notable changes to Neji will be documented in this file.

## [0.1.1] - 2027-01-01

### Fixed
- Avoid falsely marking unmodified OpenAI streaming turns as dual-track prefix rewrites when only `stream_options.include_usage` is injected.
- Eliminate signed negative zero (`$-0.0000`) formatting in `neji run` summaries when all turns in a run are unpriced.

### Added
- Prebuilt installation instructions and Gatekeeper notes in `README.md`.
- Verified release SHA-256 checksums in `packaging/homebrew/neji.rb`.

## [0.1.0] - 2026-12-31

### Added
- Local zero-root-cert LLM reverse proxy for Anthropic `/v1/messages`, OpenAI `/v1/chat/completions` (including DeepSeek `prompt_cache_hit_tokens`), and OpenAI `/v1/responses`.
- Byte- and line-level Prompt Cache Prefix Diff engine (`tools → system → messages`) with 11 `CacheStatus` classifications and Fix Prompt export.
- MCP Schema Tax & zombie tool auditor (auto-namespace + passive `.mcp.json` parsing + manual regrouping).
- 100% lossless guardrails (breakpoint-safe `tools[]` sorting, canonical JSON Schema key sorting, optional Anthropic `cache_control` auto-breakpoints with 4-breakpoint cap and 400 fallback) and three-state (`off / warn / block`) circuit breaker.
- Native macOS menu bar oscilloscope + Inspector (Tauri 2) and headless CLI (`neji start` / `neji run` CI gate / `neji status` / `neji report`).
