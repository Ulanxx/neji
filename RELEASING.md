# Neji 发布、签名公证与种子用户验证手册

## 1. 发布前本地全量检查

```bash
pnpm install --frozen-lockfile
pnpm typecheck && pnpm test && pnpm build
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo build -p neji-cli --locked
node scripts/e2e-verify.mjs
```

## 2. macOS 签名与 Apple 公证（GitHub Release 自动完成）

本地无 Developer ID 证书测试打包时使用临时自签：

```bash
APPLE_SIGNING_IDENTITY="-" pnpm exec tauri build --ci --bundles app,dmg -- --locked
```

对外分发给外部开发者（免 Gatekeeper 拦截）时，在 GitHub 仓库 **Settings → Secrets and variables → Actions** 配置以下 6 个标准 Tauri 2 Secrets 后，推送 `v0.1.0` 标签即自动触发签名、公证、上传 `.dmg` / 多架构 CLI 与 `SHA256SUMS.txt`：

| Secret 名称 | 说明 |
| --- | --- |
| `APPLE_CERTIFICATE` | Developer ID Application `.p12` 证书的 Base64 内容 |
| `APPLE_CERTIFICATE_PASSWORD` | 导出 `.p12` 时设置的密码 |
| `APPLE_SIGNING_IDENTITY` | 如 `Developer ID Application: Your Name (TEAMID)` |
| `APPLE_ID` | Apple Developer 账号邮箱 |
| `APPLE_PASSWORD` | App 专用密码（App-Specific Password） |
| `APPLE_TEAM_ID` | 10 位 Apple Team ID |

## 3. Homebrew 一行安装同步

Release 生成 `SHA256SUMS.txt` 后，将各架构哈希填入 [packaging/homebrew/neji.rb](packaging/homebrew/neji.rb) 并推送到 `Ulanxx/homebrew-tap`：

```bash
brew install Ulanxx/tap/neji
```

## 4. 5 位种子开发者验证清单（进入付费商业化门槛）

- [ ] 至少 5 位月 API 账单 `>$100`（按 Token 实付）的自建 Agent 开发者接入 `http://127.0.0.1:4318`（开箱默认 `Warn`，零破坏业务）。
- [ ] 当场抓出至少 1 处可省 `>20%` 费用的 Cache Miss 或僵尸 MCP Schema，且开启无损稳缓存后真实上游 `cache_read_input_tokens` 显著上升。
- [ ] 录制 15 秒核心演示：菜单栏红柱跳动 → 点开 Popover 定位首次分叉行 → 一键开启无损稳缓存后下一轮变绿。
