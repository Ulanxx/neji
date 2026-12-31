/** 统一前端通信层：自动适配 Tauri 2 IPC/Events 与 `neji start --ui` 本地受保护 HTTP/SSE。 */

import type {
  GuardrailConfig,
  McpServerAudit,
  ModelPrice,
  NejiConfig,
  RealtimeEvent,
  RuntimeStatus,
  SessionSummary,
  TurnRecord,
} from "../types";

export interface UiTransport {
  isTauri: boolean;
  getStatus(): Promise<RuntimeStatus>;
  listSessions(limit?: number): Promise<SessionSummary[]>;
  getSessionTurns(sessionId: string): Promise<TurnRecord[]>;
  recentTurns(limit?: number): Promise<TurnRecord[]>;
  getBlobText(hash: string): Promise<string | null>;
  getMcpAudit(sessionId?: string, sinceDays?: number): Promise<McpServerAudit[]>;
  getConfig(): Promise<NejiConfig>;
  setConfig(cfg: NejiConfig): Promise<RuntimeStatus>;
  setGuardrails(guardrails: GuardrailConfig): Promise<RuntimeStatus>;
  applyOverride(params: {
    session_id: string;
    allow_once?: number;
    add_budget_usd?: number;
    ignore_loop_turns?: number;
  }): Promise<RuntimeStatus>;
  listPricing(): Promise<ModelPrice[]>;
  setCustomPrice(model: string, price: ModelPrice): Promise<ModelPrice[]>;
  setMcpMapping(toolName: string, serverGroup: string): Promise<void>;
  clearTelemetry(): Promise<void>;
  openMainWindow(sessionId?: string, turnId?: string): Promise<void>;
  subscribeEvents(handler: (ev: RealtimeEvent) => void): () => void;
}

function detectTauri(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

function resolveHttpToken(): string {
  if (typeof window === "undefined") return "";
  const url = new URL(window.location.href);
  const fromQuery = url.searchParams.get("token");
  if (fromQuery) {
    sessionStorage.setItem("neji_control_token", fromQuery);
    url.searchParams.delete("token");
    window.history.replaceState({}, "", url.toString());
    return fromQuery;
  }
  return sessionStorage.getItem("neji_control_token") ?? "";
}

function createHttpTransport(): UiTransport {
  const token = resolveHttpToken();

  async function req<T>(path: string, init?: RequestInit): Promise<T> {
    const res = await fetch(path, {
      ...init,
      headers: {
        "Content-Type": "application/json",
        "x-neji-token": token,
        ...(init?.headers ?? {}),
      },
    });
    if (!res.ok) {
      throw new Error(`HTTP ${res.status}: ${await res.text()}`);
    }
    return (await res.json()) as T;
  }

  return {
    isTauri: false,
    getStatus: () => req("/api/status"),
    listSessions: (limit = 50) => req(`/api/sessions?limit=${limit}`),
    getSessionTurns: (sessionId) =>
      req(`/api/sessions/${encodeURIComponent(sessionId)}/turns`),
    recentTurns: (limit = 20) => req(`/api/turns/recent?limit=${limit}`),
    async getBlobText(hash) {
      try {
        const res = await req<{ text: string }>(`/api/blobs/${encodeURIComponent(hash)}`);
        return res.text;
      } catch {
        return null;
      }
    },
    getMcpAudit: (sessionId, sinceDays) => {
      const qs = new URLSearchParams();
      if (sessionId) qs.set("session_id", sessionId);
      if (sinceDays) qs.set("since_days", String(sinceDays));
      const suffix = qs.toString() ? `?${qs.toString()}` : "";
      return req(`/api/mcp-audit${suffix}`);
    },
    getConfig: () => req("/api/config"),
    setConfig: (cfg) => req("/api/config", { method: "POST", body: JSON.stringify(cfg) }),
    setGuardrails: (guardrails) =>
      req("/api/guardrails", { method: "POST", body: JSON.stringify(guardrails) }),
    applyOverride: (params) =>
      req("/api/override", { method: "POST", body: JSON.stringify(params) }),
    listPricing: () => req("/api/pricing"),
    setCustomPrice: (model, price) =>
      req("/api/pricing", { method: "POST", body: JSON.stringify({ model, price }) }),
    async setMcpMapping(toolName, serverGroup) {
      await req("/api/mcp-mapping", {
        method: "POST",
        body: JSON.stringify({ tool_name: toolName, server_group: serverGroup }),
      });
    },
    async clearTelemetry() {
      await req("/api/clear", { method: "POST" });
    },
    async openMainWindow(sessionId, turnId) {
      const qs = new URLSearchParams();
      if (token) qs.set("token", token);
      if (sessionId) qs.set("session", sessionId);
      if (turnId) qs.set("turn", turnId);
      window.location.href = `/?${qs.toString()}`;
    },
    subscribeEvents(handler) {
      const es = new EventSource(`/api/events?token=${encodeURIComponent(token)}`);
      es.onmessage = (msg) => {
        try {
          handler(JSON.parse(msg.data) as RealtimeEvent);
        } catch {
          // 忽略异常事件帧
        }
      };
      return () => es.close();
    },
  };
}

function createTauriTransport(): UiTransport {
  const invokePromise = import("@tauri-apps/api/core");
  const eventPromise = import("@tauri-apps/api/event");

  async function call<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
    const { invoke } = await invokePromise;
    return invoke<T>(cmd, args);
  }

  return {
    isTauri: true,
    getStatus: () => call("neji_get_status"),
    listSessions: (limit = 50) => call("neji_list_sessions", { limit }),
    getSessionTurns: (sessionId) => call("neji_get_session_turns", { sessionId }),
    recentTurns: (limit = 20) => call("neji_recent_turns", { limit }),
    getBlobText: (hash) => call("neji_get_blob_text", { hash }),
    getMcpAudit: (sessionId, sinceDays) =>
      call("neji_get_mcp_audit", { sessionId: sessionId ?? null, sinceDays: sinceDays ?? null }),
    getConfig: () => call("neji_get_config"),
    setConfig: (cfg) => call("neji_set_config", { config: cfg }),
    setGuardrails: (guardrails) => call("neji_set_guardrails", { guardrails }),
    applyOverride: (params) =>
      call("neji_apply_override", {
        sessionId: params.session_id,
        allowOnce: params.allow_once ?? 0,
        addBudgetUsd: params.add_budget_usd ?? 0,
        ignoreLoopTurns: params.ignore_loop_turns ?? 0,
      }),
    listPricing: () => call("neji_list_pricing"),
    setCustomPrice: (model, price) => call("neji_set_custom_price", { model, price }),
    setMcpMapping: (toolName, serverGroup) =>
      call("neji_set_mcp_mapping", { toolName, serverGroup }),
    clearTelemetry: () => call("neji_clear_telemetry"),
    openMainWindow: (sessionId, turnId) =>
      call("neji_open_main_window", {
        sessionId: sessionId ?? null,
        turnId: turnId ?? null,
      }),
    subscribeEvents(handler) {
      let unlistenFn: (() => void) | null = null;
      let cancelled = false;
      void eventPromise.then(({ listen }) => {
        void listen<RealtimeEvent>("neji://event", (e) => {
          if (!cancelled) handler(e.payload);
        }).then((fn) => {
          if (cancelled) {
            fn();
          } else {
            unlistenFn = fn;
          }
        });
      });
      return () => {
        cancelled = true;
        if (unlistenFn) unlistenFn();
      };
    },
  };
}

let cachedTransport: UiTransport | null = null;

export function getTransport(): UiTransport {
  if (!cachedTransport) {
    cachedTransport = detectTauri() ? createTauriTransport() : createHttpTransport();
  }
  return cachedTransport;
}
