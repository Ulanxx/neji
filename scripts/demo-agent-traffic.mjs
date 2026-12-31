#!/usr/bin/env node
/**
 * Neji 15 秒核心演示 & 端到端流量复现脚本。
 *
 * 用法：
 *   1) 测试 `neji run` CI 门禁拦截（自带本地 Mock Anthropic 上游，自动测试排序漂移）：
 *      node scripts/demo-agent-traffic.mjs --mode ci-self-contained
 *
 *   2) 配合 `neji run --fail-on-stabilizable-miss -- node scripts/demo-agent-traffic.mjs --mode client-only`:
 *      先在终端设置 ANTHROPIC_BASE_URL=http://127.0.0.1:<mock_port>，由 `neji run` 自动串联接管。
 *
 *   3) 对接正在运行的 Neji 桌面 App / `neji start --ui`（重演 $0.38 红柱 -> 开启稳缓存 -> $0.035 绿柱）：
 *      node scripts/demo-agent-traffic.mjs --mode mock-server --port 19191
 *      然后把 Neji 默认 Anthropic 上游指向 http://127.0.0.1:19191 或通过 --mode client-only 打入代理。
 */

import http from "node:http";

const args = process.argv.slice(2);
function getArg(name, fallback) {
  const idx = args.indexOf(name);
  if (idx >= 0 && args[idx + 1]) return args[idx + 1];
  return fallback;
}

const mode = getArg("--mode", "client-only");
const mockPort = Number(getArg("--port", "0"));
const sessionId = getArg("--session", `demo-${Date.now()}`);

function startMockAnthropicServer(port = 0) {
  let lastPrefixKey = "";
  const server = http.createServer((req, res) => {
    if (req.method !== "POST" || !req.url?.includes("/messages")) {
      res.writeHead(404, { "Content-Type": "application/json" });
      res.end(JSON.stringify({ error: "not found" }));
      return;
    }
    const chunks = [];
    req.on("data", (c) => chunks.push(c));
    req.on("end", () => {
      const body = JSON.parse(Buffer.concat(chunks).toString("utf8"));
      const prefixKey = `${JSON.stringify(body.tools ?? [])}|${JSON.stringify(body.system ?? "")}`;
      const isHit = lastPrefixKey !== "" && lastPrefixKey === prefixKey;
      lastPrefixKey = prefixKey;

      const usage = isHit
        ? {
            input_tokens: 180,
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: 96000,
            output_tokens: 64,
          }
        : {
            input_tokens: 180,
            cache_creation_input_tokens: 96000,
            cache_read_input_tokens: 0,
            output_tokens: 64,
          };

      const respBody = {
        id: `msg_${Date.now()}`,
        type: "message",
        role: "assistant",
        model: body.model ?? "claude-sonnet-4-5",
        content: [
          { type: "text", text: isHit ? "Cache HIT turn completed." : "Cache MISS turn rebuilt." },
          {
            type: "tool_use",
            id: `tu_${Date.now()}`,
            name: "mcp__github__list_issues",
            input: { repo: "Ulanxx/neji", state: "open" },
          },
        ],
        stop_reason: "tool_use",
        usage,
      };
      res.writeHead(200, { "Content-Type": "application/json" });
      res.end(JSON.stringify(respBody));
    });
  });

  return new Promise((resolve) => {
    server.listen(port, "127.0.0.1", () => {
      const addr = server.address();
      resolve({ server, port: addr.port });
    });
  });
}

function buildPayload({ swappedTools, timestamp, turnNum }) {
  const pad = "Detailed repository rule and MCP documentation context. ".repeat(90);
  const toolsOrdered = [
    {
      name: "mcp__github__list_issues",
      description: `List GitHub issues. ${pad}`,
      input_schema: {
        type: "object",
        properties: { repo: { type: "string" }, state: { type: "string" } },
      },
    },
    {
      name: "mcp__github__delete_release",
      description: `Zombie tool never called. ${pad}`,
      input_schema: { type: "object", properties: { tag: { type: "string" } } },
    },
    {
      name: "mcp__linear__archive_project",
      description: `Zombie Linear MCP schema eating tokens every turn. ${pad}`,
      input_schema: { type: "object", properties: { project_id: { type: "string" } } },
      cache_control: { type: "ephemeral" },
    },
  ];
  const toolsSwapped = [
    {
      name: "mcp__linear__archive_project",
      description: `Zombie Linear MCP schema eating tokens every turn. ${pad}`,
      input_schema: { type: "object", properties: { project_id: { type: "string" } } },
    },
    {
      name: "mcp__github__delete_release",
      description: `Zombie tool never called. ${pad}`,
      input_schema: { type: "object", properties: { tag: { type: "string" } } },
    },
    {
      name: "mcp__github__list_issues",
      description: `List GitHub issues. ${pad}`,
      input_schema: {
        type: "object",
        properties: { state: { type: "string" }, repo: { type: "string" } },
      },
      cache_control: { type: "ephemeral" },
    },
  ];

  const messages = [];
  for (let i = 1; i <= turnNum; i += 1) {
    messages.push({ role: "user", content: `Investigate step ${i} for Neji demo` });
    if (i < turnNum) {
      messages.push({ role: "assistant", content: `Completed step ${i}` });
    }
  }

  return {
    model: "claude-sonnet-4-5",
    max_tokens: 256,
    tools: swappedTools ? toolsSwapped : toolsOrdered,
    system: [
      {
        type: "text",
        text: `Line 1: You are an autonomous coding agent.\nLine 2: Keep edits minimal.\nCurrent time: ${timestamp}\n${pad}`,
        cache_control: { type: "ephemeral" },
      },
    ],
    messages,
  };
}

async function sendTurn(baseUrl, payload, idx) {
  const res = await fetch(`${baseUrl.replace(/\/$/, "")}/v1/messages`, {
    method: "POST",
    headers: {
      "Content-Type": "application/json",
      "x-api-key": "sk-ant-demo-key",
      "anthropic-version": "2023-06-01",
      "x-neji-session": sessionId,
    },
    body: JSON.stringify(payload),
  });
  const data = await res.json();
  console.log(
    `Turn #${idx}: HTTP ${res.status} | cache_read=${data.usage?.cache_read_input_tokens ?? 0} | cache_write=${data.usage?.cache_creation_input_tokens ?? 0}`,
  );
}

async function main() {
  if (mode === "mock-server") {
    const { port } = await startMockAnthropicServer(mockPort || 19191);
    console.log(`Mock Anthropic upstream running at http://127.0.0.1:${port}`);
    return;
  }

  const baseUrl = process.env.ANTHROPIC_BASE_URL || "http://127.0.0.1:4318";
  const scenario = getArg("--scenario", "order-drift");

  if (scenario === "timestamp") {
    await sendTurn(
      baseUrl,
      buildPayload({ swappedTools: false, timestamp: "2026-12-31T21:00:01Z", turnNum: 1 }),
      1,
    );
    await sendTurn(
      baseUrl,
      buildPayload({ swappedTools: false, timestamp: "2026-12-31T21:00:09Z", turnNum: 2 }),
      2,
    );
    return;
  }

  // 默认场景：Turn 1 冷启动 -> Turn 2 工具顺序漂移（触发红柱）-> Turn 3 再次漂移
  const fixedTs = "2026-12-31T21:00:00Z";
  await sendTurn(baseUrl, buildPayload({ swappedTools: false, timestamp: fixedTs, turnNum: 1 }), 1);
  await sendTurn(baseUrl, buildPayload({ swappedTools: true, timestamp: fixedTs, turnNum: 2 }), 2);
  await sendTurn(baseUrl, buildPayload({ swappedTools: false, timestamp: fixedTs, turnNum: 3 }), 3);
}

main().catch((err) => {
  console.error(err);
  process.exit(1);
});
