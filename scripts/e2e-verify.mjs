#!/usr/bin/env node
/**
 * Neji 端到端自动验收脚本（供本地与 GitHub Actions CI 共同调用）。
 *
 * 覆盖：
 * 1. 工具顺序漂移：neji run --fail-on-stabilizable-miss 精准识别并退出码 3，且准确核算 Wasted USD；
 * 2. 无损稳缓存：neji run --stabilize --max-miss-rate 0.10 兜住变绿，退出码 0，同时双轨仍检出入站 raw 抖动；
 * 3. 动态时间戳击穿：定位 system[0] Line 3 并产出结构化 Fix Prompt；
 * 4. OpenAI Chat & Responses 协议透明转发与 cached_tokens 统计；
 * 5. 纯内存 Ephemeral 模式 + 控制面未授权 401 鉴权校验 + 双前端页面 200 可达。
 */

import { spawn } from "node:child_process";

function runCmd(cmd, args, opts = {}) {
  return new Promise((resolve, reject) => {
    const child = spawn(cmd, args, {
      ...opts,
      stdio: ["ignore", "pipe", "pipe"],
    });
    let stdout = "";
    let stderr = "";
    child.stdout.on("data", (d) => {
      stdout += d.toString("utf8");
    });
    child.stderr.on("data", (d) => {
      stderr += d.toString("utf8");
    });
    child.on("error", reject);
    child.on("close", (code) => resolve({ status: code, stdout, stderr }));
  });
}
import fs from "node:fs";
import http from "node:http";
import os from "node:os";
import path from "node:path";

function startMultiProtocolMockServer() {
  let lastAnthropicPrefix = "";
  let lastOpenaiPrefix = "";
  let lastResponsesInstr = "";

  const server = http.createServer((req, res) => {
    const chunks = [];
    req.on("data", (c) => chunks.push(c));
    req.on("end", () => {
      const raw = Buffer.concat(chunks).toString("utf8");
      const body = raw ? JSON.parse(raw) : {};

      if (req.url?.includes("/v1/messages")) {
        const key = `${JSON.stringify(body.tools ?? [])}|${JSON.stringify(body.system ?? "")}`;
        const hit = lastAnthropicPrefix !== "" && lastAnthropicPrefix === key;
        lastAnthropicPrefix = key;
        const usage = hit
          ? { input_tokens: 180, cache_creation_input_tokens: 0, cache_read_input_tokens: 96000, output_tokens: 64 }
          : { input_tokens: 180, cache_creation_input_tokens: 96000, cache_read_input_tokens: 0, output_tokens: 64 };
        res.writeHead(200, { "Content-Type": "application/json" });
        res.end(
          JSON.stringify({
            id: `msg_${Date.now()}`,
            type: "message",
            role: "assistant",
            model: body.model ?? "claude-sonnet-4-5",
            content: [
              { type: "text", text: hit ? "Anthropic cache HIT" : "Anthropic cache MISS" },
              {
                type: "tool_use",
                id: `tu_${Date.now()}`,
                name: "mcp__github__list_issues",
                input: { repo: "Ulanxx/neji", state: "open" },
              },
            ],
            stop_reason: "tool_use",
            usage,
          }),
        );
        return;
      }

      if (req.url?.includes("/chat/completions")) {
        const key = JSON.stringify(body.messages?.[0] ?? "");
        const hit = lastOpenaiPrefix !== "" && lastOpenaiPrefix === key;
        lastOpenaiPrefix = key;
        res.writeHead(200, { "Content-Type": "application/json" });
        res.end(
          JSON.stringify({
            id: `chatcmpl_${Date.now()}`,
            object: "chat.completion",
            model: body.model ?? "gpt-5.4",
            choices: [
              {
                index: 0,
                message: { role: "assistant", content: "OpenAI chat ok" },
                finish_reason: "stop",
              },
            ],
            usage: {
              prompt_tokens: 20480,
              completion_tokens: 40,
              total_tokens: 20520,
              prompt_tokens_details: { cached_tokens: hit ? 19200 : 0 },
            },
          }),
        );
        return;
      }

      if (req.url?.includes("/responses")) {
        const key = `${body.instructions ?? ""}|${JSON.stringify(body.tools ?? [])}`;
        const hit = lastResponsesInstr !== "" && lastResponsesInstr === key;
        lastResponsesInstr = key;
        res.writeHead(200, { "Content-Type": "application/json" });
        res.end(
          JSON.stringify({
            id: `resp_${Date.now()}`,
            status: "completed",
            model: body.model ?? "gpt-5.4",
            output: [
              {
                type: "message",
                content: [{ type: "output_text", text: "OpenAI responses ok" }],
              },
            ],
            usage: {
              input_tokens: 16000,
              output_tokens: 55,
              input_tokens_details: { cached_tokens: hit ? 15360 : 0 },
            },
          }),
        );
        return;
      }

      res.writeHead(404, { "Content-Type": "application/json" });
      res.end(JSON.stringify({ error: "not found" }));
    });
  });

  return new Promise((resolve) => {
    server.listen(0, "127.0.0.1", () => {
      resolve({ server, port: server.address().port });
    });
  });
}

function assert(cond, msg) {
  if (!cond) throw new Error(`Assertion failed: ${msg}`);
}

async function main() {
  const nejiBin = path.resolve("target/debug/neji");
  assert(fs.existsSync(nejiBin), `Binary not found: ${nejiBin}`);

  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), "neji-ci-e2e-"));
  const { server, port: mockPort } = await startMultiProtocolMockServer();
  const mockUrl = `http://127.0.0.1:${mockPort}`;

  try {
    // 1. 排序漂移：应被 --fail-on-stabilizable-miss 拦截返回 3，且准确核算 Wasted USD
    const resFail = await runCmd(
      nejiBin,
      [
        "--data-dir",
        tmpDir,
        "run",
        "--fail-on-stabilizable-miss",
        "--json",
        "--",
        "node",
        "scripts/demo-agent-traffic.mjs",
        "--mode",
        "client-only",
      ],
      {
        env: { ...process.env, ANTHROPIC_BASE_URL: mockUrl },
      },
    );
    assert(resFail.status === 3, `Expected exit 3 on drift, got ${resFail.status}: ${resFail.stderr}`);
    const reportFail = JSON.parse(resFail.stdout.slice(resFail.stdout.indexOf("{")));
    assert(reportFail.avoidable_misses === 2, `Expected 2 misses, got ${reportFail.avoidable_misses}`);
    assert(reportFail.total_wasted_usd > 0.6, `Expected >$0.60 wasted, got ${reportFail.total_wasted_usd}`);

    // 2. 开启 --stabilize：上游变绿，--max-miss-rate 0.10 放行返回 0
    const resPass = await runCmd(
      nejiBin,
      [
        "--data-dir",
        tmpDir,
        "run",
        "--stabilize",
        "--max-miss-rate",
        "0.10",
        "--json",
        "--",
        "node",
        "scripts/demo-agent-traffic.mjs",
        "--mode",
        "client-only",
      ],
      {
        env: { ...process.env, ANTHROPIC_BASE_URL: mockUrl },
      },
    );
    assert(resPass.status === 0, `Expected exit 0 with --stabilize, got ${resPass.status}: ${resPass.stdout}`);
    const reportPass = JSON.parse(resPass.stdout.slice(resPass.stdout.indexOf("{")));
    assert(reportPass.avoidable_misses === 0, `Expected 0 misses when stabilized, got ${reportPass.avoidable_misses}`);
    assert(reportPass.stabilizable_raw_misses === 2, "Expected raw track to still detect 2 inbound drifts");
    assert(reportPass.total_saved_usd > 0.5, `Expected >$0.50 saved, got ${reportPass.total_saved_usd}`);

    // 3. 系统提示词 Line 3 时间戳击穿验证
    const resTs = await runCmd(
      nejiBin,
      [
        "--data-dir",
        tmpDir,
        "run",
        "--max-miss-rate",
        "0.10",
        "--persist",
        "--",
        "node",
        "scripts/demo-agent-traffic.mjs",
        "--mode",
        "client-only",
        "--scenario",
        "timestamp",
      ],
      {
        env: { ...process.env, ANTHROPIC_BASE_URL: mockUrl },
      },
    );
    assert(resTs.status === 3, `Expected timestamp miss to fail gate with 3, got ${resTs.status}`);
    const fixOut = await runCmd(
      nejiBin,
      ["--data-dir", tmpDir, "report", "--format", "fix-prompt"],
    );
    assert(fixOut.status === 0, "neji report fix-prompt should succeed");
    assert(fixOut.stdout.includes("line 3"), `Expected line 3 in fix-prompt, got: ${fixOut.stdout}`);
    assert(fixOut.stdout.includes("miss_dynamic_token"), "Expected miss_dynamic_token classification");

    // 4. Ephemeral 纯内存常驻代理 + OpenAI Chat/Responses 转发 + 控制面 401/200 安全检查
    const proxyPort = 14388;
    const daemon = spawn(
      nejiBin,
      ["--data-dir", tmpDir, "start", "--ephemeral", "--port", String(proxyPort), "--ui"],
      {
        env: { ...process.env },
        stdio: ["ignore", "pipe", "pipe"],
      },
    );
    await new Promise((r) => setTimeout(r, 700));
    try {
      const stRes = await runCmd(nejiBin, ["--data-dir", tmpDir, "status", "--json"]);
      assert(stRes.status === 0, `neji status failed: ${stRes.stderr}`);
      const st = JSON.parse(stRes.stdout);
      assert(st.ephemeral === true, "Expected ephemeral=true");
      assert(st.proxy_addr === `127.0.0.1:${proxyPort}`, `Unexpected proxy_addr ${st.proxy_addr}`);

      // 配置默认上游为 Mock，测试 OpenAI Chat & Responses 两轮命中
      const runtimeMeta = JSON.parse(fs.readFileSync(path.join(tmpDir, "runtime.json"), "utf8"));
      const cfgResp = await fetch(`http://${st.control_addr}/api/config`, {
        headers: { "x-neji-token": runtimeMeta.control_token },
      });
      const cfg = await cfgResp.json();
      cfg.default_openai_upstream = mockUrl;
      await fetch(`http://${st.control_addr}/api/config`, {
        method: "POST",
        headers: {
          "Content-Type": "application/json",
          "x-neji-token": runtimeMeta.control_token,
        },
        body: JSON.stringify(cfg),
      });

      const bigSys = "Static OpenAI system instructions. ".repeat(150);
      for (let i = 1; i <= 2; i += 1) {
        const chatR = await fetch(`http://127.0.0.1:${proxyPort}/v1/chat/completions`, {
          method: "POST",
          headers: {
            "Content-Type": "application/json",
            Authorization: "Bearer sk-test-never-persist",
            "x-neji-session": "oai-chat-e2e",
          },
          body: JSON.stringify({
            model: "gpt-5.4",
            messages: [
              { role: "system", content: bigSys },
              { role: "user", content: `turn ${i}` },
            ],
          }),
        });
        assert(chatR.status === 200, `OpenAI chat turn ${i} failed`);

        const respR = await fetch(`http://127.0.0.1:${proxyPort}/v1/responses`, {
          method: "POST",
          headers: {
            "Content-Type": "application/json",
            Authorization: "Bearer sk-test-never-persist",
            "x-neji-session": "oai-resp-e2e",
          },
          body: JSON.stringify({
            model: "gpt-5.4",
            instructions: bigSys,
            input: [{ role: "user", content: `resp turn ${i}` }],
          }),
        });
        assert(respR.status === 200, `OpenAI responses turn ${i} failed`);
      }

      // 控制面安全鉴权与静态双页校验
      const unauth = await fetch(`http://${st.control_addr}/api/status`);
      assert(unauth.status === 401, `Expected 401 without token, got ${unauth.status}`);
      const mainHtml = await fetch(`http://${st.control_addr}/`);
      const popHtml = await fetch(`http://${st.control_addr}/popover.html`);
      assert(mainHtml.status === 200 && popHtml.status === 200, "UI HTML pages must return 200");

      const stAfter = JSON.parse(
        (await runCmd(nejiBin, ["--data-dir", tmpDir, "status", "--json"])).stdout,
      );
      assert(stAfter.today.turn_count === 4, `Expected 4 OpenAI turns recorded, got ${stAfter.today.turn_count}`);
      assert(stAfter.today.saved_by_cache_usd > 0, "Expected non-zero cache savings for OpenAI turns");
    } finally {
      daemon.kill("SIGINT");
    }

    console.log("ALL NEJI E2E CHECKS PASSED (Anthropic drift/stabilize/timestamp + OpenAI Chat/Responses + Ephemeral Control API)");
  } finally {
    server.closeAllConnections?.();
    server.close();
    fs.rmSync(tmpDir, { recursive: true, force: true });
  }
}

main().catch((err) => {
  console.error(err);
  process.exit(1);
});
