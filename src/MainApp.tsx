import { useEffect, useState } from "react";
import {
  Activity,
  Check,
  Copy,
  Globe,
  Layers,
  ShieldCheck,
  Sliders,
  Trash2,
} from "lucide-react";
import { t } from "./i18n";
import { useNejiStore } from "./store/useNejiStore";
import { getTransport } from "./transport";
import { formatUsd, isAvoidableMiss } from "./types";
import { PrefixDiffView } from "./components/PrefixDiffView";
import { McpAuditView } from "./components/McpAuditView";
import { GuardrailPanel } from "./components/GuardrailPanel";

export function MainApp() {
  const {
    locale,
    setLocale,
    status,
    config,
    sessions,
    selectedSessionId,
    sessionTurns,
    selectedTurnId,
    mcpAudit,
    pricing,
    activeTab,
    setActiveTab,
    bootstrap,
    selectSession,
    selectTurn,
    toggleLosslessStabilizer,
    cycleGuardMode,
    updateGuardrails,
    updateConfig,
    saveCustomPrice,
    saveMcpMapping,
    clearTelemetry,
    handleEvent,
  } = useNejiStore();

  const [copiedEnv, setCopiedEnv] = useState(false);
  const [prefillPriceModel, setPrefillPriceModel] = useState<string | null>(null);
  const transport = getTransport();

  useEffect(() => {
    const qs = new URLSearchParams(window.location.search);
    void bootstrap(qs.get("session"), qs.get("turn"));
    const unsub = transport.subscribeEvents(handleEvent);

    // Tauri 主窗口接受 Popover 发来的精准会话/轮次跳转事件
    let unlistenNav: (() => void) | null = null;
    if (transport.isTauri) {
      void import("@tauri-apps/api/event").then(({ listen }) => {
        void listen<{ session_id?: string | null; turn_id?: string | null }>(
          "neji://navigate",
          (e) => {
            if (e.payload.session_id) {
              setActiveTab("diff");
              void selectSession(e.payload.session_id, e.payload.turn_id);
            }
          },
        ).then((fn) => {
          unlistenNav = fn;
        });
      });
    }

    return () => {
      unsub();
      if (unlistenNav) unlistenNav();
    };
  }, []);

  const tr = t(locale);
  const today = status?.today;
  const proxyAddr = status?.proxy_addr || "127.0.0.1:4318";
  const stabilizerOn = Boolean(
    config?.guardrails.stabilize_tools_order && config?.guardrails.stabilize_schema_keys,
  );
  const guardMode = config?.guardrails.guard_mode ?? "warn";
  const selectedTurn =
    sessionTurns.find((item) => item.id === selectedTurnId) ??
    sessionTurns[sessionTurns.length - 1] ??
    null;

  async function copyEnv() {
    await navigator.clipboard.writeText(
      `export ANTHROPIC_BASE_URL=http://${proxyAddr}\nexport OPENAI_BASE_URL=http://${proxyAddr}/v1`,
    );
    setCopiedEnv(true);
    setTimeout(() => setCopiedEnv(false), 1500);
  }

  return (
    <div className="main-shell">
      {/* 顶部精密仪器栏（Tauri Overlay Titlebar 兼容） */}
      <header className={`main-titlebar ${transport.isTauri ? "" : "web-mode"}`}>
        <div style={{ display: "flex", alignItems: "center", gap: 10, minWidth: 0 }}>
          <div className="brand-mark">
            <span className={`status-dot ${today?.health ?? "idle"}`} />
            <span>NEJI</span>
          </div>
          <span className="badge mono titlebar-hide-compact">http://{proxyAddr}</span>
          {status?.ephemeral && <span className="badge warn">{tr.ephemeral}</span>}
          <button type="button" onClick={() => void copyEnv()}>
            {copiedEnv ? <Check size={13} /> : <Copy size={13} />}
            {copiedEnv ? tr.copied : tr.copyEnv}
          </button>
        </div>

        <div className="no-drag" style={{ display: "flex", alignItems: "center", gap: 8 }}>
          <div className="mono titlebar-metrics">
            <span>
              {tr.spent}: <strong>{formatUsd(today?.actual_cost_usd ?? 0, 2)}</strong>
            </span>
            <span style={{ color: "var(--green)" }}>
              {tr.saved}: <strong>{formatUsd(today?.saved_by_cache_usd ?? 0, 2)}</strong>
            </span>
            <span style={{ color: "var(--red)" }}>
              {tr.wasted}: <strong>{formatUsd(today?.wasted_miss_usd ?? 0, 2)}</strong>
            </span>
          </div>

          <button
            type="button"
            className={stabilizerOn ? "btn-primary" : ""}
            onClick={() => void toggleLosslessStabilizer()}
          >
            <ShieldCheck size={13} />
            {stabilizerOn ? tr.stabilizerOn : tr.enableStabilizer}
          </button>

          <button
            type="button"
            className={
              guardMode === "block" ? "btn-danger" : guardMode === "warn" ? "btn-amber" : ""
            }
            onClick={() => void cycleGuardMode()}
          >
            {guardMode === "block"
              ? tr.guardBlock
              : guardMode === "warn"
                ? tr.guardWarn
                : tr.guardOff}
          </button>

          <button
            type="button"
            className="btn-ghost"
            onClick={() => setLocale(locale === "en" ? "zh-CN" : "en")}
          >
            <Globe size={13} /> {locale === "en" ? "中文" : "EN"}
          </button>
        </div>
      </header>

      <div className="main-body">
        {/* 左栏：会话列表 */}
        <aside className="sidebar">
          <div className="sidebar-head">
            <span>
              {tr.sessions} ({sessions.length})
            </span>
            <button
              type="button"
              className="btn-ghost"
              style={{ fontSize: 11 }}
              onClick={() => void clearTelemetry()}
              title={tr.clearData}
            >
              <Trash2 size={12} /> {tr.clearData}
            </button>
          </div>

          <div className="session-list">
            {sessions.length === 0 ? (
              <div style={{ padding: 14, color: "var(--ink-3)", fontSize: 12 }}>
                {tr.noSessions}
              </div>
            ) : (
              sessions.map((s) => {
                const hitPct = Math.round(
                  (s.total_cache_read_tokens / Math.max(1, s.total_input_tokens)) * 100,
                );
                const isActive = s.id === selectedSessionId;
                return (
                  <button
                    key={s.id}
                    type="button"
                    className={`session-item ${isActive ? "active" : ""}`}
                    onClick={() => {
                      setActiveTab("diff");
                      void selectSession(s.id);
                    }}
                  >
                    <div className="session-title">{s.title}</div>
                    <div className="session-meta mono">
                      <span>
                        {s.model} · {s.turn_count}t
                      </span>
                      <span>
                        {s.has_unpriced ? "Unpriced" : formatUsd(s.total_actual_cost_usd, 3)}
                      </span>
                    </div>
                    <div className="session-meta">
                      <span
                        className={`badge ${
                          s.has_tripped
                            ? "miss"
                            : isAvoidableMiss(s.last_status)
                              ? "miss"
                              : s.last_status === "hit"
                                ? "hit"
                                : "cold"
                        }`}
                        style={{ fontSize: 10, padding: "1px 6px" }}
                      >
                        {s.has_tripped ? "429 TRIPPED" : tr.statusLabels[s.last_status]}
                      </span>
                      <span className="mono">{hitPct}% hit</span>
                    </div>
                    <div className="hit-meter">
                      <div
                        className={`hit-meter-fill ${hitPct < 40 && s.avoidable_miss_count > 0 ? "low" : ""}`}
                        style={{ width: `${Math.max(4, hitPct)}%` }}
                      />
                    </div>
                  </button>
                );
              })
            )}
          </div>
        </aside>

        {/* 主工作区 */}
        <main className="workspace">
          <div className="tabbar">
            <div className="tabs">
              <button
                type="button"
                className={`tab-btn ${activeTab === "diff" ? "active" : ""}`}
                onClick={() => setActiveTab("diff")}
              >
                <Activity size={13} /> {tr.prefixDiff}
              </button>
              <button
                type="button"
                className={`tab-btn ${activeTab === "mcp" ? "active" : ""}`}
                onClick={() => setActiveTab("mcp")}
              >
                <Layers size={13} /> {tr.mcpAudit}
              </button>
              <button
                type="button"
                className={`tab-btn ${activeTab === "settings" ? "active" : ""}`}
                onClick={() => setActiveTab("settings")}
              >
                <Sliders size={13} /> {tr.guardrails}
              </button>
            </div>
          </div>

          <div className="workspace-content">
            {activeTab === "diff" && (
              <PrefixDiffView
                turns={sessionTurns}
                selectedTurn={selectedTurn}
                locale={locale}
                stabilizerOn={stabilizerOn}
                onSelectTurn={selectTurn}
                onEnableStabilizer={() => void toggleLosslessStabilizer()}
                onOpenPricingForModel={(model) => {
                  setPrefillPriceModel(model);
                  setActiveTab("settings");
                }}
              />
            )}

            {activeTab === "mcp" && (
              <McpAuditView
                servers={mcpAudit}
                locale={locale}
                onAssignGroup={saveMcpMapping}
              />
            )}

            {activeTab === "settings" && (
              <GuardrailPanel
                config={config}
                pricing={pricing}
                prefillModel={prefillPriceModel}
                onUpdateGuardrails={updateGuardrails}
                onUpdateConfig={updateConfig}
                onSaveCustomPrice={saveCustomPrice}
              />
            )}
          </div>
        </main>
      </div>
    </div>
  );
}
