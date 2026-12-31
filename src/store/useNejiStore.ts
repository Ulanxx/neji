/** Neji 前端全局状态库（Zustand）：管理实时示波轮次、会话选择、护栏配置与双语偏好。 */

import { create } from "zustand";
import type { Locale } from "../i18n";
import { getTransport } from "../transport";
import type {
  GuardMode,
  GuardrailConfig,
  McpServerAudit,
  ModelPrice,
  NejiConfig,
  RealtimeEvent,
  RuntimeStatus,
  SessionSummary,
  TurnRecord,
} from "../types";

interface NejiState {
  loading: boolean;
  error: string | null;
  locale: Locale;
  status: RuntimeStatus | null;
  config: NejiConfig | null;
  sessions: SessionSummary[];
  recentTurns: TurnRecord[];
  selectedSessionId: string | null;
  sessionTurns: TurnRecord[];
  selectedTurnId: string | null;
  mcpAudit: McpServerAudit[];
  pricing: ModelPrice[];
  activeTab: "diff" | "mcp" | "settings";
  lastAlert: { session_id: string; rule_id: string; blocked: boolean; message: string } | null;

  setLocale(locale: Locale): void;
  setActiveTab(tab: "diff" | "mcp" | "settings"): void;
  bootstrap(initialSession?: string | null, initialTurn?: string | null): Promise<void>;
  refreshAll(): Promise<void>;
  selectSession(sessionId: string, preferredTurnId?: string | null): Promise<void>;
  selectTurn(turnId: string): void;
  toggleLosslessStabilizer(): Promise<void>;
  cycleGuardMode(next?: GuardMode): Promise<void>;
  updateGuardrails(partial: Partial<GuardrailConfig>): Promise<void>;
  updateConfig(cfg: NejiConfig): Promise<void>;
  applyOverride(sessionId: string, allowOnce: number, addBudgetUsd: number): Promise<void>;
  saveCustomPrice(model: string, price: ModelPrice): Promise<void>;
  saveMcpMapping(toolName: string, serverGroup: string): Promise<void>;
  clearTelemetry(): Promise<void>;
  handleEvent(ev: RealtimeEvent): void;
}

export const useNejiStore = create<NejiState>((set, get) => ({
  loading: true,
  error: null,
  locale: "en",
  status: null,
  config: null,
  sessions: [],
  recentTurns: [],
  selectedSessionId: null,
  sessionTurns: [],
  selectedTurnId: null,
  mcpAudit: [],
  pricing: [],
  activeTab: "diff",
  lastAlert: null,

  setLocale(locale) {
    set({ locale });
    const cfg = get().config;
    if (cfg && cfg.locale !== locale) {
      void get().updateConfig({ ...cfg, locale });
    }
  },

  setActiveTab(tab) {
    set({ activeTab: tab });
    if (tab === "mcp") {
      void getTransport()
        .getMcpAudit(undefined, 7)
        .then((mcpAudit) => set({ mcpAudit }));
    }
  },

  async bootstrap(initialSession, initialTurn) {
    set({ loading: true, error: null });
    try {
      const tr = getTransport();
      const [status, config, sessions, recentTurns, mcpAudit, pricing] = await Promise.all([
        tr.getStatus(),
        tr.getConfig(),
        tr.listSessions(60),
        tr.recentTurns(20),
        tr.getMcpAudit(undefined, 7),
        tr.listPricing(),
      ]);

      const locale: Locale = config.locale === "zh-CN" ? "zh-CN" : "en";
      set({ status, config, sessions, recentTurns, mcpAudit, pricing, locale, loading: false });

      const targetSession = initialSession ?? sessions[0]?.id ?? null;
      if (targetSession) {
        await get().selectSession(targetSession, initialTurn);
      }
    } catch (e) {
      set({ loading: false, error: String(e) });
    }
  },

  async refreshAll() {
    try {
      const tr = getTransport();
      const [status, sessions, recentTurns, mcpAudit] = await Promise.all([
        tr.getStatus(),
        tr.listSessions(60),
        tr.recentTurns(20),
        tr.getMcpAudit(undefined, 7),
      ]);
      set({ status, sessions, recentTurns, mcpAudit });
      const curSid = get().selectedSessionId;
      if (curSid) {
        const sessionTurns = await tr.getSessionTurns(curSid);
        set({ sessionTurns });
      }
    } catch {
      // 轮询/事件刷新静默容错
    }
  },

  async selectSession(sessionId, preferredTurnId) {
    set({ selectedSessionId: sessionId });
    const turns = await getTransport().getSessionTurns(sessionId);
    const chosen =
      preferredTurnId && turns.some((t) => t.id === preferredTurnId)
        ? preferredTurnId
        : turns[turns.length - 1]?.id ?? null;
    set({ sessionTurns: turns, selectedTurnId: chosen });
  },

  selectTurn(turnId) {
    set({ selectedTurnId: turnId });
  },

  async toggleLosslessStabilizer() {
    const cfg = get().config;
    if (!cfg) return;
    const currentlyOn =
      cfg.guardrails.stabilize_tools_order && cfg.guardrails.stabilize_schema_keys;
    await get().updateGuardrails({
      stabilize_tools_order: !currentlyOn,
      stabilize_schema_keys: !currentlyOn,
    });
  },

  async cycleGuardMode(next) {
    const cfg = get().config;
    if (!cfg) return;
    const target: GuardMode =
      next ?? (cfg.guardrails.guard_mode === "block" ? "warn" : "block");
    await get().updateGuardrails({ guard_mode: target });
  },

  async updateGuardrails(partial) {
    const cfg = get().config;
    if (!cfg) return;
    const merged: GuardrailConfig = { ...cfg.guardrails, ...partial };
    const status = await getTransport().setGuardrails(merged);
    set({ status, config: { ...cfg, guardrails: merged } });
  },

  async updateConfig(cfg) {
    const status = await getTransport().setConfig(cfg);
    set({ status, config: cfg });
  },

  async applyOverride(sessionId, allowOnce, addBudgetUsd) {
    const status = await getTransport().applyOverride({
      session_id: sessionId,
      allow_once: allowOnce,
      add_budget_usd: addBudgetUsd,
      ignore_loop_turns: allowOnce > 0 ? 1 : 0,
    });
    set({ status, lastAlert: null });
  },

  async saveCustomPrice(model, price) {
    const pricing = await getTransport().setCustomPrice(model, price);
    set({ pricing });
  },

  async saveMcpMapping(toolName, serverGroup) {
    await getTransport().setMcpMapping(toolName, serverGroup);
    const mcpAudit = await getTransport().getMcpAudit(undefined, 7);
    set({ mcpAudit });
  },

  async clearTelemetry() {
    await getTransport().clearTelemetry();
    set({
      sessions: [],
      recentTurns: [],
      sessionTurns: [],
      selectedSessionId: null,
      selectedTurnId: null,
      mcpAudit: [],
      lastAlert: null,
    });
    await get().refreshAll();
  },

  handleEvent(ev) {
    if (ev.type === "turn_recorded") {
      const state = get();
      const nextRecent = [...state.recentTurns.filter((t) => t.id !== ev.turn.id), ev.turn].slice(
        -20,
      );
      set({
        recentTurns: nextRecent,
        status: state.status ? { ...state.status, today: ev.today } : state.status,
      });
      // 若当前正选中该会话，即时追加并自动聚焦最新轮次
      if (state.selectedSessionId === ev.turn.session_id) {
        const nextTurns = [
          ...state.sessionTurns.filter((t) => t.id !== ev.turn.id),
          ev.turn,
        ];
        set({ sessionTurns: nextTurns, selectedTurnId: ev.turn.id });
      } else if (!state.selectedSessionId) {
        set({
          selectedSessionId: ev.turn.session_id,
          sessionTurns: [ev.turn],
          selectedTurnId: ev.turn.id,
        });
      }
      // 异步刷新会话列表汇总与 MCP 审计
      void getTransport()
        .listSessions(60)
        .then((sessions) => set({ sessions }));
    } else if (ev.type === "guardrail_alert") {
      set((s) => ({
        lastAlert: {
          session_id: ev.session_id,
          rule_id: ev.rule_id,
          blocked: ev.blocked,
          message: ev.message,
        },
        status: s.status ? { ...s.status, today: ev.today } : s.status,
      }));
    } else if (ev.type === "config_updated") {
      void Promise.all([getTransport().getStatus(), getTransport().getConfig()]).then(
        ([status, config]) => set({ status, config }),
      );
    } else if (ev.type === "data_cleared") {
      void get().refreshAll();
    }
  },
}));
