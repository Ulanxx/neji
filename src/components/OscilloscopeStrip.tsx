import { useState } from "react";
import { t, type Locale } from "../i18n";
import {
  formatTokens,
  formatUsd,
  isAvoidableMiss,
  totalInputTokens,
  type TurnRecord,
} from "../types";

interface Props {
  turns: TurnRecord[];
  locale: Locale;
  selectedTurnId?: string | null;
  title?: string;
  onSelectTurn: (turn: TurnRecord) => void;
}

function barKind(turn: TurnRecord): "hit" | "miss" | "warn" | "cold" {
  if (turn.guardrail.blocked) return "warn";
  if (turn.cache_status === "hit") return "hit";
  if (isAvoidableMiss(turn.cache_status)) return "miss";
  if (
    turn.cache_status === "miss_ttl_expired" ||
    turn.cache_status === "miss_upstream_evicted"
  ) {
    return "warn";
  }
  return "cold";
}

export function OscilloscopeStrip({
  turns,
  locale,
  selectedTurnId,
  title,
  onSelectTurn,
}: Props) {
  const [hovered, setHovered] = useState<TurnRecord | null>(null);
  const tr = t(locale);
  const visible = turns.slice(-20);
  const slots: (TurnRecord | null)[] = [
    ...Array(Math.max(0, 20 - visible.length)).fill(null),
    ...visible,
  ];

  // 计算纵轴归一化基准（优先按实付美元，若全为 Unpriced 则按输入 token）
  const maxCost = Math.max(
    0.005,
    ...visible.map((item) => item.cost.actual_cost_usd ?? 0),
  );
  const maxTokens = Math.max(
    1024,
    ...visible.map((item) => totalInputTokens(item.usage)),
  );
  const allUnpriced = visible.length > 0 && visible.every((i) => i.cost.unpriced);

  const active = hovered ?? visible[visible.length - 1] ?? null;

  return (
    <div className="scope-box">
      <div className="scope-header">
        <span>{title ?? tr.recentTurns}</span>
        <span className="mono">
          {visible.length > 0
            ? allUnpriced
              ? `PEAK ${formatTokens(maxTokens)} tok`
              : `PEAK ${formatUsd(maxCost)}`
            : "IDLE"}
        </span>
      </div>

      <div className="scope-bars">
        {slots.map((turn, idx) => {
          if (!turn) {
            return (
              <div key={`empty-${idx}`} className="scope-bar-slot">
                <div className="scope-bar empty" />
              </div>
            );
          }
          const ratio = allUnpriced
            ? totalInputTokens(turn.usage) / maxTokens
            : (turn.cost.actual_cost_usd ?? 0.002) / maxCost;
          const pct = Math.max(12, Math.min(100, Math.round(ratio * 100)));
          const kind = barKind(turn);
          const isSelected = selectedTurnId === turn.id;
          return (
            <button
              key={turn.id}
              type="button"
              className={`scope-bar-slot${isSelected ? " selected" : ""}`}
              onMouseEnter={() => setHovered(turn)}
              onMouseLeave={() => setHovered(null)}
              onClick={() => onSelectTurn(turn)}
              title={`Turn #${turn.turn_index} · ${formatUsd(turn.cost.actual_cost_usd)}`}
            >
              <div className={`scope-bar ${kind}`} style={{ height: `${pct}%` }} />
            </button>
          );
        })}
      </div>

      <div className="scope-tooltip mono">
        {active ? (
          <>
            <span>
              #{active.turn_index} · {tr.statusLabels[active.cache_status]}
              {active.guardrail.blocked ? " [429 BLOCKED]" : ""}
            </span>
            <span>
              {formatUsd(active.cost.actual_cost_usd)} ·{" "}
              {Math.round(
                (active.usage.cache_read_tokens /
                  Math.max(1, totalInputTokens(active.usage))) *
                  100,
              )}
              % hit
            </span>
          </>
        ) : (
          <span>—</span>
        )}
      </div>
    </div>
  );
}
