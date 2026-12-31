import { useEffect, useState } from "react";
import { Check, Copy, AlertTriangle, ShieldCheck, ChevronDown, ChevronRight } from "lucide-react";
import { t, type Locale } from "../i18n";
import { getTransport } from "../transport";
import {
  formatTokens,
  formatUsd,
  isAvoidableMiss,
  isStabilizable,
  totalInputTokens,
  type SectionRef,
  type TurnRecord,
} from "../types";
import { OscilloscopeStrip } from "./OscilloscopeStrip";

interface Props {
  turns: TurnRecord[];
  selectedTurn: TurnRecord | null;
  locale: Locale;
  stabilizerOn: boolean;
  onSelectTurn: (turnId: string) => void;
  onEnableStabilizer: () => void;
  onOpenPricingForModel: (model: string) => void;
}

function statusBadgeClass(status: TurnRecord["cache_status"]): string {
  if (status === "hit") return "badge hit";
  if (isAvoidableMiss(status)) return "badge miss";
  if (status === "miss_ttl_expired" || status === "miss_upstream_evicted") return "badge warn";
  return "badge cold";
}

export function PrefixDiffView({
  turns,
  selectedTurn,
  locale,
  stabilizerOn,
  onSelectTurn,
  onEnableStabilizer,
  onOpenPricingForModel,
}: Props) {
  const tr = t(locale);
  const [track, setTrack] = useState<"sent" | "raw">("sent");
  const [copiedFix, setCopiedFix] = useState(false);
  const [expandedHash, setExpandedHash] = useState<string | null>(null);
  const [blobCache, setBlobCache] = useState<Record<string, string>>({});
  const [respText, setRespText] = useState<string | null>(null);

  useEffect(() => {
    setExpandedHash(null);
    setRespText(null);
    const hash = selectedTurn?.response_summary.text_blob_hash;
    if (!hash) return;
    let active = true;
    void getTransport()
      .getBlobText(hash)
      .then((text) => {
        if (active) setRespText(text);
      });
    return () => {
      active = false;
    };
  }, [selectedTurn?.id]);

  if (!selectedTurn) {
    return (
      <div className="panel-card" style={{ color: "var(--ink-3)" }}>
        {tr.noSessions}
      </div>
    );
  }

  const activeStatus =
    track === "sent" ? selectedTurn.cache_status : selectedTurn.raw_cache_status;
  const activeDiv =
    track === "sent" ? selectedTurn.first_divergence : selectedTurn.raw_first_divergence;
  const activeRefs: SectionRef[] =
    track === "sent" ? selectedTurn.sent_refs : selectedTurn.raw_refs;

  const totalIn = totalInputTokens(selectedTurn.usage);
  const hitPct = Math.round(
    (selectedTurn.usage.cache_read_tokens / Math.max(1, totalIn)) * 100,
  );
  const prevented = selectedTurn.cost.prevented_waste_usd ?? 0;

  async function toggleBlob(hash: string) {
    if (expandedHash === hash) {
      setExpandedHash(null);
      return;
    }
    setExpandedHash(hash);
    if (!blobCache[hash]) {
      const text = await getTransport().getBlobText(hash);
      setBlobCache((prev) => ({ ...prev, [hash]: text ?? "<empty>" }));
    }
  }

  async function copyFix() {
    if (!selectedTurn?.fix_prompt) return;
    await navigator.clipboard.writeText(selectedTurn.fix_prompt);
    setCopiedFix(true);
    setTimeout(() => setCopiedFix(false), 1600);
  }

  return (
    <>
      <OscilloscopeStrip
        turns={turns}
        locale={locale}
        selectedTurnId={selectedTurn.id}
        title={`SESSION TIMELINE · ${turns.length} TURNS`}
        onSelectTurn={(item) => onSelectTurn(item.id)}
      />

      {selectedTurn.cost.unpriced && (
        <div
          className="panel-card"
          style={{
            borderColor: "var(--amber-line)",
            background: "var(--amber-dim)",
            display: "flex",
            justifyContent: "space-between",
            alignItems: "center",
          }}
        >
          <span style={{ color: "var(--amber)" }}>
            <AlertTriangle size={14} style={{ verticalAlign: "-2px", marginRight: 6 }} />
            {tr.unpricedHint} (<span className="mono">{selectedTurn.model}</span>)
          </span>
          <button
            type="button"
            className="btn-amber"
            onClick={() => onOpenPricingForModel(selectedTurn.model)}
          >
            {tr.addRate}
          </button>
        </div>
      )}

      {/* 轮次摘要与 Sent/Raw 双轨切换 */}
      <div className="panel-card">
        <div className="panel-title">
          <div style={{ display: "flex", alignItems: "center", gap: 8 }}>
            <span className="mono">
              Turn #{selectedTurn.turn_index} · {selectedTurn.model}
            </span>
            <span className={statusBadgeClass(activeStatus)}>
              {tr.statusLabels[activeStatus]}
            </span>
            {selectedTurn.guardrail.blocked && (
              <span className="badge miss">429 BLOCKED ({selectedTurn.guardrail.tripped_rule})</span>
            )}
            {prevented > 0 && (
              <span className="badge hit">
                <ShieldCheck size={12} /> {tr.shielded} {formatUsd(prevented)}
              </span>
            )}
          </div>

          <div style={{ display: "flex", gap: 6 }}>
            <button
              type="button"
              className={track === "sent" ? "btn-primary" : ""}
              onClick={() => setTrack("sent")}
            >
              {tr.sentTrack}
            </button>
            <button
              type="button"
              className={track === "raw" ? "btn-primary" : ""}
              onClick={() => setTrack("raw")}
            >
              {tr.rawTrack}
            </button>
          </div>
        </div>

        <div
          className="mono"
          style={{
            display: "grid",
            gridTemplateColumns: "repeat(5, 1fr)",
            gap: 8,
            fontSize: 12,
          }}
        >
          <div className="metric-card">
            <div className="metric-label">{tr.spent}</div>
            <div className="metric-value">{formatUsd(selectedTurn.cost.actual_cost_usd)}</div>
          </div>
          <div className="metric-card">
            <div className="metric-label">{tr.saved}</div>
            <div className="metric-value green">
              {formatUsd(selectedTurn.cost.saved_by_cache_usd)}
            </div>
          </div>
          <div className="metric-card">
            <div className="metric-label">{tr.wasted}</div>
            <div className="metric-value red">
              {formatUsd(selectedTurn.cost.wasted_miss_usd)}
            </div>
          </div>
          <div className="metric-card">
            <div className="metric-label">{tr.hitRate}</div>
            <div className={`metric-value ${hitPct >= 75 ? "green" : hitPct > 0 ? "amber" : ""}`}>
              {hitPct}%
            </div>
          </div>
          <div className="metric-card">
            <div className="metric-label">TOKENS (R / W / IN / OUT)</div>
            <div style={{ fontSize: 12, marginTop: 6, color: "var(--ink-2)" }}>
              {formatTokens(selectedTurn.usage.cache_read_tokens)} /{" "}
              {formatTokens(
                selectedTurn.usage.cache_write_5m_tokens +
                  selectedTurn.usage.cache_write_1h_tokens,
              )}{" "}
              / {formatTokens(selectedTurn.usage.uncached_input_tokens)} /{" "}
              {formatTokens(selectedTurn.usage.output_tokens)}
            </div>
          </div>
        </div>

        {selectedTurn.notes.length > 0 && (
          <div style={{ marginTop: 10, display: "flex", flexDirection: "column", gap: 4 }}>
            {selectedTurn.notes.map((n, i) => (
              <div
                key={i}
                style={{
                  fontSize: 11.5,
                  color: "var(--ink-2)",
                  background: "var(--bg-card)",
                  padding: "6px 9px",
                  borderRadius: 6,
                  border: "1px solid var(--line)",
                }}
              >
                {n}
              </div>
            ))}
          </div>
        )}
      </div>

      {/* 首次字节/行分叉精准定位卡 */}
      {(activeDiv || selectedTurn.fix_prompt) && (
        <div
          className="panel-card"
          style={{
            borderColor: isAvoidableMiss(activeStatus)
              ? "var(--red-line)"
              : "var(--line-strong)",
          }}
        >
          <div className="panel-title">
            <span style={{ color: isAvoidableMiss(activeStatus) ? "var(--red)" : "var(--ink)" }}>
              {tr.firstDivergence}
              {activeDiv
                ? ` · ${activeDiv.json_path} · Line ${activeDiv.line_no} (~${formatTokens(
                    activeDiv.invalidated_suffix_tokens,
                  )} suffix tokens invalidated)`
                : ""}
            </span>
            <div style={{ display: "flex", gap: 6 }}>
              {isStabilizable(activeStatus) && !stabilizerOn && (
                <button type="button" className="btn-primary" onClick={onEnableStabilizer}>
                  <ShieldCheck size={13} /> {tr.enableStabilizer}
                </button>
              )}
              {selectedTurn.fix_prompt && (
                <button type="button" onClick={copyFix}>
                  {copiedFix ? <Check size={13} /> : <Copy size={13} />}
                  {copiedFix ? tr.copied : tr.copyFixPrompt}
                </button>
              )}
            </div>
          </div>

          {activeDiv && (
            <div className="code-snippet mono">
              <span className="diff-del">- {activeDiv.before_excerpt}</span>
              <span className="diff-add">+ {activeDiv.after_excerpt}</span>
            </div>
          )}

          {selectedTurn.fix_prompt && (
            <div
              className="code-snippet mono"
              style={{ marginTop: 8, color: "var(--ink-2)", fontSize: 11.5 }}
            >
              {selectedTurn.fix_prompt}
            </div>
          )}
        </div>
      )}

      {/* 协议真实前缀段结构（tools -> system -> messages） */}
      <div className="panel-card">
        <div className="panel-title">
          <span>PREFIX STRUCTURE ({selectedTurn.protocol})</span>
          <span className="mono" style={{ color: "var(--ink-3)", fontWeight: 400 }}>
            {activeRefs.length} blocks · click row to inspect raw blob
          </span>
        </div>

        {activeRefs.map((sec, idx) => {
          const isDiv =
            activeDiv !== null &&
            activeDiv.section === sec.section &&
            activeDiv.item_index === sec.index;
          const isBeforeDiv =
            activeDiv === null
              ? selectedTurn.cache_status === "hit"
              : idx <
                activeRefs.findIndex(
                  (r) => r.section === activeDiv.section && r.index === activeDiv.item_index,
                );
          const isOpen = expandedHash === sec.blob_hash;
          return (
            <div key={`${sec.section}-${sec.index}-${idx}`}>
              <div
                className={`section-row ${isDiv ? "diverged" : isBeforeDiv ? "hit" : ""}`}
                style={{ cursor: "pointer" }}
                onClick={() => void toggleBlob(sec.blob_hash)}
              >
                <span className="mono section-label-cell" title={sec.label}>
                  {isOpen ? (
                    <ChevronDown size={13} style={{ flexShrink: 0 }} />
                  ) : (
                    <ChevronRight size={13} style={{ flexShrink: 0 }} />
                  )}
                  <span className="section-label-text">{sec.label}</span>
                </span>
                <span style={{ color: "var(--ink-2)" }}>
                  {sec.has_cache_control ? (
                    <span className="badge hit">
                      cache_control{sec.cache_ttl ? ` (${sec.cache_ttl})` : ""}
                    </span>
                  ) : isDiv ? (
                    <span className="badge miss">DIVERGED HERE</span>
                  ) : (
                    <span className="mono" style={{ fontSize: 11, color: "var(--ink-3)" }}>
                      {sec.blob_hash.slice(0, 12)}
                    </span>
                  )}
                </span>
                <span className="mono" style={{ textAlign: "right", color: "var(--ink-2)" }}>
                  ~{formatTokens(sec.est_tokens)} tok
                </span>
                <span className="mono" style={{ textAlign: "right", color: "var(--ink-3)" }}>
                  {sec.byte_len} B
                </span>
              </div>
              {isOpen && (
                <div
                  className="code-snippet mono"
                  style={{ marginBottom: 8, maxHeight: 240, overflowY: "auto" }}
                >
                  {blobCache[sec.blob_hash] ?? "Loading…"}
                </div>
              )}
            </div>
          );
        })}
      </div>

      {/* 3A 拍板：响应文本与工具调用复盘抽屉 */}
      <div className="panel-card">
        <div className="panel-title">
          <span>{tr.responseReplay}</span>
          <span className="mono" style={{ color: "var(--ink-3)", fontWeight: 400 }}>
            stop_reason: {selectedTurn.response_summary.stop_reason ?? "—"} ·{" "}
            {selectedTurn.latency_ms}ms
            {selectedTurn.first_byte_ms !== null
              ? ` (TTFB ${selectedTurn.first_byte_ms}ms)`
              : ""}
          </span>
        </div>

        {respText && (
          <div
            className="code-snippet"
            style={{ marginBottom: 8, maxHeight: 180, overflowY: "auto", whiteSpace: "pre-wrap" }}
          >
            {respText}
          </div>
        )}

        {selectedTurn.response_summary.tool_calls.length > 0 ? (
          <div style={{ display: "flex", flexDirection: "column", gap: 6 }}>
            {selectedTurn.response_summary.tool_calls.map((tc, i) => (
              <div key={i} className="code-snippet mono">
                <div style={{ color: "var(--amber)", marginBottom: 3 }}>
                  tool_call: {tc.name}{" "}
                  <span style={{ color: "var(--ink-3)" }}>
                    fp:{tc.fingerprint.slice(0, 10)}
                  </span>
                </div>
                <div style={{ color: "var(--ink-2)" }}>{tc.arguments_json}</div>
              </div>
            ))}
          </div>
        ) : (
          !respText && (
            <div style={{ color: "var(--ink-3)", fontSize: 12 }}>
              No response body or tool calls recorded for this turn.
            </div>
          )
        )}
      </div>
    </>
  );
}
