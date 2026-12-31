import { useEffect, useState } from "react";
import {
  Check,
  Copy,
  ExternalLink,
  ShieldAlert,
  ShieldCheck,
  Globe,
} from "lucide-react";
import { t } from "./i18n";
import { useNejiStore } from "./store/useNejiStore";
import { getTransport } from "./transport";
import {
  formatTokens,
  formatUsd,
  isAvoidableMiss,
  isStabilizable,
} from "./types";
import { OscilloscopeStrip } from "./components/OscilloscopeStrip";

/** 420×540 菜单栏示波器速览窗（支撑 15 秒核心演示：红柱跳动 → 直指分叉 → 一键稳缓存变绿）。 */
export function PopoverApp() {
  const {
    locale,
    setLocale,
    status,
    config,
    recentTurns,
    lastAlert,
    bootstrap,
    handleEvent,
    toggleLosslessStabilizer,
    cycleGuardMode,
    applyOverride,
  } = useNejiStore();

  const [copiedEnv, setCopiedEnv] = useState(false);
  const [copiedFix, setCopiedFix] = useState(false);

  useEffect(() => {
    void bootstrap();
    const unsub = getTransport().subscribeEvents(handleEvent);
    return unsub;
  }, []);

  const tr = t(locale);
  const today = status?.today;
  const proxyAddr = status?.proxy_addr || "127.0.0.1:4318";
  const latestTurn = recentTurns[recentTurns.length - 1] ?? null;
  const latestMiss = [...recentTurns].reverse().find((item) => isAvoidableMiss(item.cache_status));
  const focusTurn =
    latestTurn && (latestTurn.cost.prevented_waste_usd ?? 0) > 0
      ? latestTurn
      : latestMiss ?? latestTurn;

  const stabilizerOn = Boolean(
    config?.guardrails.stabilize_tools_order && config?.guardrails.stabilize_schema_keys,
  );
  const guardMode = config?.guardrails.guard_mode ?? "warn";

  async function copyEnvExports() {
    const snippet = `export ANTHROPIC_BASE_URL=http://${proxyAddr}\nexport OPENAI_BASE_URL=http://${proxyAddr}/v1`;
    await navigator.clipboard.writeText(snippet);
    setCopiedEnv(true);
    setTimeout(() => setCopiedEnv(false), 1500);
  }

  async function copyFixPrompt() {
    if (!focusTurn?.fix_prompt) return;
    await navigator.clipboard.writeText(focusTurn.fix_prompt);
    setCopiedFix(true);
    setTimeout(() => setCopiedFix(false), 1500);
  }

  const isShieldedNow = Boolean(
    focusTurn &&
      (focusTurn.cost.prevented_waste_usd ?? 0) > 0 &&
      focusTurn.cache_status === "hit",
  );
  const isMissFocus = Boolean(focusTurn && isAvoidableMiss(focusTurn.cache_status));

  return (
    <div className="popover-shell">
      {/* 顶部栏 */}
      <div className="popover-topbar">
        <div className="brand-mark">
          <span className={`status-dot ${today?.health ?? "idle"}`} />
          <span>NEJI</span>
          <span className="badge mono" style={{ fontSize: 10 }}>
            {status?.ephemeral ? tr.ephemeral : proxyAddr}
          </span>
        </div>

        <div style={{ display: "flex", gap: 4 }}>
          <button
            type="button"
            style={{ padding: "4px 7px", fontSize: 11 }}
            onClick={() => void copyEnvExports()}
          >
            {copiedEnv ? <Check size={12} /> : <Copy size={12} />}
            {copiedEnv ? tr.copied : tr.copyEnv}
          </button>
          <button
            type="button"
            className="btn-ghost"
            style={{ padding: "4px 6px", fontSize: 11 }}
            onClick={() => setLocale(locale === "en" ? "zh-CN" : "en")}
            title="Switch Language"
          >
            <Globe size={12} /> {locale === "en" ? "中" : "EN"}
          </button>
        </div>
      </div>

      {/* 今日三口径等宽大数字 */}
      <div className="metric-grid-3 mono">
        <div className="metric-card">
          <div className="metric-label">{tr.spent}</div>
          <div className="metric-value">{formatUsd(today?.actual_cost_usd ?? 0, 2)}</div>
        </div>
        <div className="metric-card">
          <div className="metric-label">{tr.saved}</div>
          <div className="metric-value green">{formatUsd(today?.saved_by_cache_usd ?? 0, 2)}</div>
        </div>
        <div className="metric-card">
          <div className="metric-label">{tr.wasted}</div>
          <div className="metric-value red">{formatUsd(today?.wasted_miss_usd ?? 0, 2)}</div>
        </div>
      </div>

      {/* 实时示波器条 */}
      <OscilloscopeStrip
        turns={recentTurns}
        locale={locale}
        selectedTurnId={focusTurn?.id}
        onSelectTurn={(turn) => void getTransport().openMainWindow(turn.session_id, turn.id)}
      />

      {/* 熔断 / 告警临时放行条 */}
      {lastAlert && (
        <div
          className="metric-card"
          style={{
            borderColor: lastAlert.blocked ? "var(--red-line)" : "var(--amber-line)",
            background: lastAlert.blocked ? "var(--red-dim)" : "var(--amber-dim)",
            display: "flex",
            justifyContent: "space-between",
            alignItems: "center",
            gap: 8,
          }}
        >
          <span style={{ fontSize: 11.5, color: lastAlert.blocked ? "var(--red)" : "var(--amber)" }}>
            <ShieldAlert size={13} style={{ verticalAlign: "-2px", marginRight: 4 }} />
            {lastAlert.message}
          </span>
          {lastAlert.blocked && (
            <div style={{ display: "flex", gap: 4, flexShrink: 0 }}>
              <button
                type="button"
                style={{ padding: "3px 6px", fontSize: 11 }}
                onClick={() => void applyOverride(lastAlert.session_id, 1, 0)}
              >
                {tr.allowOnce}
              </button>
              <button
                type="button"
                style={{ padding: "3px 6px", fontSize: 11 }}
                onClick={() => void applyOverride(lastAlert.session_id, 0, 5)}
              >
                {tr.addBudget}
              </button>
            </div>
          )}
        </div>
      )}

      {/* 最新根因 / 护栏兜住高亮卡片 */}
      <div className={`diag-card ${isShieldedNow ? "shielded" : isMissFocus ? "miss" : ""}`}>
        {focusTurn ? (
          <>
            <div style={{ display: "flex", justifyContent: "space-between", alignItems: "center" }}>
              <span className={`badge ${isShieldedNow ? "hit" : isMissFocus ? "miss" : "cold"}`}>
                {isShieldedNow
                  ? `${tr.shielded} ${formatUsd(focusTurn.cost.prevented_waste_usd)}`
                  : tr.statusLabels[focusTurn.cache_status]}
              </span>
              <span className="mono" style={{ fontSize: 11, color: "var(--ink-2)" }}>
                Turn #{focusTurn.turn_index} · {formatUsd(focusTurn.cost.actual_cost_usd)}
              </span>
            </div>

            {focusTurn.first_divergence ? (
              <div className="code-snippet mono">
                <div style={{ color: "var(--ink-3)", marginBottom: 3 }}>
                  {focusTurn.first_divergence.json_path} · Line {focusTurn.first_divergence.line_no}{" "}
                  (~{formatTokens(focusTurn.first_divergence.invalidated_suffix_tokens)} tok lost)
                </div>
                <span className="diff-del">- {focusTurn.first_divergence.before_excerpt}</span>
                <span className="diff-add">+ {focusTurn.first_divergence.after_excerpt}</span>
              </div>
            ) : (
              <div style={{ fontSize: 12, color: "var(--ink-2)" }}>
                {isShieldedNow
                  ? `Lossless stabilizer fixed inbound ${tr.statusLabels[focusTurn.raw_cache_status]} — upstream cache hit cleanly.`
                  : focusTurn.notes[0] ??
                    `Model ${focusTurn.model} · ${formatTokens(
                      focusTurn.usage.cache_read_tokens,
                    )} cached read tokens.`}
              </div>
            )}

            <div style={{ display: "flex", gap: 6, marginTop: "auto" }}>
              {(isStabilizable(focusTurn.cache_status) ||
                isStabilizable(focusTurn.raw_cache_status) ||
                stabilizerOn) && (
                <button
                  type="button"
                  className={stabilizerOn ? "btn-primary" : "btn-danger"}
                  style={{ flex: 1, justifyContent: "center" }}
                  onClick={() => void toggleLosslessStabilizer()}
                >
                  <ShieldCheck size={13} />
                  {stabilizerOn ? tr.stabilizerOn : tr.enableStabilizer}
                </button>
              )}
              {focusTurn.fix_prompt && (
                <button type="button" onClick={() => void copyFixPrompt()}>
                  {copiedFix ? <Check size={13} /> : <Copy size={13} />}
                  {copiedFix ? tr.copied : tr.copyFixPrompt}
                </button>
              )}
            </div>
          </>
        ) : (
          <div style={{ color: "var(--ink-3)", margin: "auto", textAlign: "center", fontSize: 12 }}>
            <div>{tr.noTraffic}</div>
            <div className="mono" style={{ color: "var(--ink-2)", marginTop: 4 }}>
              http://{proxyAddr}
            </div>
          </div>
        )}
      </div>

      {/* 底部快控栏 */}
      <div className="popover-footer">
        <button
          type="button"
          className={
            guardMode === "block" ? "btn-danger" : guardMode === "warn" ? "btn-amber" : ""
          }
          style={{ fontSize: 11.5 }}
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
          onClick={() =>
            void getTransport().openMainWindow(focusTurn?.session_id, focusTurn?.id)
          }
        >
          {tr.openInspector} <ExternalLink size={12} />
        </button>
      </div>
    </div>
  );
}
