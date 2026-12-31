import { useEffect, useState } from "react";
import { Shield, Plus, Trash2 } from "lucide-react";
import type {
  CacheDialect,
  GuardMode,
  GuardrailConfig,
  ModelPrice,
  NejiConfig,
  WireProtocol,
} from "../types";

interface Props {
  config: NejiConfig | null;
  pricing: ModelPrice[];
  prefillModel?: string | null;
  onUpdateGuardrails: (partial: Partial<GuardrailConfig>) => Promise<void>;
  onUpdateConfig: (cfg: NejiConfig) => Promise<void>;
  onSaveCustomPrice: (model: string, price: ModelPrice) => Promise<void>;
}

export function GuardrailPanel({
  config,
  pricing,
  prefillModel,
  onUpdateGuardrails,
  onUpdateConfig,
  onSaveCustomPrice,
}: Props) {
  const [priceModel, setPriceModel] = useState(prefillModel ?? "");
  const [inputRate, setInputRate] = useState("3.0");
  const [outputRate, setOutputRate] = useState("15.0");
  const [cacheReadRate, setCacheReadRate] = useState("0.3");
  const [mcpPath, setMcpPath] = useState("");
  const [profileName, setProfileName] = useState("");
  const [profileUrl, setProfileUrl] = useState("");
  const [profileProto, setProfileProto] = useState<WireProtocol>("openai-chat");
  const [profileDialect, setProfileDialect] = useState<CacheDialect>("generic");

  useEffect(() => {
    if (prefillModel) setPriceModel(prefillModel);
  }, [prefillModel]);

  if (!config) return null;
  const g = config.guardrails;

  async function submitPrice() {
    const model = priceModel.trim();
    const inp = Number(inputRate);
    const out = Number(outputRate);
    const cr = Number(cacheReadRate);
    if (!model || Number.isNaN(inp) || Number.isNaN(out) || Number.isNaN(cr)) return;
    await onSaveCustomPrice(model, {
      model_pattern: model.toLowerCase(),
      input_per_mtok: inp,
      output_per_mtok: out,
      cache_read_per_mtok: cr,
      cache_write_5m_per_mtok: inp * 1.25,
      cache_write_1h_per_mtok: inp * 2.0,
      min_cacheable_tokens: 1024,
      default_ttl_secs: 300,
    });
    setPriceModel("");
  }

  async function addMcpPath() {
    const clean = mcpPath.trim();
    if (!clean) return;
    if (config!.mcp_config_paths.includes(clean)) return;
    await onUpdateConfig({
      ...config!,
      mcp_config_paths: [...config!.mcp_config_paths, clean],
    });
    setMcpPath("");
  }

  async function removeMcpPath(target: string) {
    await onUpdateConfig({
      ...config!,
      mcp_config_paths: config!.mcp_config_paths.filter((p) => p !== target),
    });
  }

  async function addProfile() {
    const name = profileName.trim().toLowerCase().replace(/[^a-z0-9_-]/g, "");
    const url = profileUrl.trim();
    if (!name || !url) return;
    await onUpdateConfig({
      ...config!,
      profiles: {
        ...config!.profiles,
        [name]: {
          upstream_base_url: url,
          wire_protocol: profileProto,
          cache_dialect: profileDialect,
        },
      },
    });
    setProfileName("");
    setProfileUrl("");
  }

  async function removeProfile(name: string) {
    const next = { ...config!.profiles };
    delete next[name];
    await onUpdateConfig({ ...config!, profiles: next });
  }

  return (
    <>
      <div className="panel-card">
        <div className="panel-title">
          <span>
            <Shield size={13} style={{ verticalAlign: "-2px", marginRight: 5 }} />
            100% LOSSLESS CACHE STABILIZER (ZERO SEMANTIC MUTATION)
          </span>
        </div>

        <div className="setting-row">
          <div>
            <strong>Deterministic Tool Ordering (Breakpoint-Safe)</strong>
            <div className="setting-desc">
              Sorts <code>tools[]</code> alphabetically while keeping trailing/section Anthropic{" "}
              <code>cache_control</code> anchors intact.
            </div>
          </div>
          <input
            type="checkbox"
            checked={g.stabilize_tools_order}
            onChange={(e) => void onUpdateGuardrails({ stabilize_tools_order: e.target.checked })}
          />
        </div>

        <div className="setting-row">
          <div>
            <strong>Canonical JSON Schema Key Sorting</strong>
            <div className="setting-desc">
              Recursively sorts JSON object keys inside tool schemas without touching array order or
              values.
            </div>
          </div>
          <input
            type="checkbox"
            checked={g.stabilize_schema_keys}
            onChange={(e) => void onUpdateGuardrails({ stabilize_schema_keys: e.target.checked })}
          />
        </div>

        <div className="setting-row">
          <div>
            <strong>Anthropic Auto Breakpoints (Max 4, Auto-Fallback on 400)</strong>
            <div className="setting-desc">
              Native Anthropic only. Adds missing ephemeral breakpoints on tools/system/penultimate
              turn without overriding user TTLs.
            </div>
          </div>
          <div style={{ display: "flex", gap: 10, alignItems: "center" }}>
            <label style={{ fontSize: 11.5, color: "var(--ink-2)" }}>
              <input
                type="checkbox"
                checked={g.auto_breakpoints_dry_run}
                onChange={(e) =>
                  void onUpdateGuardrails({ auto_breakpoints_dry_run: e.target.checked })
                }
              />{" "}
              Dry-Run
            </label>
            <input
              type="checkbox"
              checked={g.auto_breakpoints}
              onChange={(e) => void onUpdateGuardrails({ auto_breakpoints: e.target.checked })}
            />
          </div>
        </div>
      </div>

      <div className="panel-card">
        <div className="panel-title">
          <span>THREE-STATE CIRCUIT BREAKER (DEFAULT: WARN)</span>
        </div>

        <div className="setting-row">
          <div>
            <strong>Global Guard Mode</strong>
            <div className="setting-desc">
              <code>Warn</code> logs & alerts without interrupting runs. Arm <code>Block</code> to
              return protocol-standard HTTP 429 locally.
            </div>
          </div>
          <select
            value={g.guard_mode}
            onChange={(e) => void onUpdateGuardrails({ guard_mode: e.target.value as GuardMode })}
          >
            <option value="off">Off</option>
            <option value="warn">Warn (Observe Only)</option>
            <option value="block">Block (HTTP 429)</option>
          </select>
        </div>

        <div className="setting-row">
          <div>
            <strong>Session Spend Cap (USD)</strong>
            <div className="setting-desc">Applies to priced models only; overrideable +$5 live.</div>
          </div>
          <input
            className="mono"
            type="number"
            step="0.5"
            style={{ width: 96 }}
            value={g.session_cap_usd ?? ""}
            onChange={(e) =>
              void onUpdateGuardrails({
                session_cap_usd: e.target.value ? Number(e.target.value) : null,
              })
            }
          />
        </div>

        <div className="setting-row">
          <div>
            <strong>Daily Spend Cap (USD, Excludes CI Runs)</strong>
            <div className="setting-desc">Protects against overnight runaway agent loops.</div>
          </div>
          <input
            className="mono"
            type="number"
            step="1"
            style={{ width: 96 }}
            value={g.daily_cap_usd ?? ""}
            onChange={(e) =>
              void onUpdateGuardrails({
                daily_cap_usd: e.target.value ? Number(e.target.value) : null,
              })
            }
          />
        </div>

        <div className="setting-row">
          <div>
            <strong>Repeated Identical Tool-Call Loop Threshold (Turns)</strong>
            <div className="setting-desc">
              Continuous cache misses alone emit a warn-only bleed alert and never trip 429.
            </div>
          </div>
          <input
            className="mono"
            type="number"
            min={2}
            max={20}
            style={{ width: 96 }}
            value={g.loop_threshold}
            onChange={(e) =>
              void onUpdateGuardrails({ loop_threshold: Math.max(2, Number(e.target.value) || 5) })
            }
          />
        </div>
      </div>

      {/* 命名上游 Profile 与 .mcp.json 被动解析 */}
      <div className="panel-card">
        <div className="panel-title">
          <span>UPSTREAM PROFILES (/u/&lt;name&gt;/...) & PASSIVE .mcp.json</span>
        </div>

        <div style={{ marginBottom: 12 }}>
          {Object.entries(config.profiles).map(([name, p]) => (
            <div key={name} className="setting-row">
              <div className="mono" style={{ fontSize: 12 }}>
                <strong>/u/{name}</strong> → {p.upstream_base_url}{" "}
                <span className="badge">{p.wire_protocol}</span>{" "}
                <span className="badge cold">{p.cache_dialect}</span>
              </div>
              <button type="button" className="btn-ghost" onClick={() => void removeProfile(name)}>
                <Trash2 size={13} />
              </button>
            </div>
          ))}

          <div style={{ display: "flex", gap: 6, marginTop: 8, flexWrap: "wrap" }}>
            <input
              placeholder="profile (e.g. relay)"
              value={profileName}
              onChange={(e) => setProfileName(e.target.value)}
              style={{ width: 140 }}
            />
            <input
              placeholder="https://upstream.example.com"
              value={profileUrl}
              onChange={(e) => setProfileUrl(e.target.value)}
              style={{ flex: 1, minWidth: 200 }}
            />
            <select
              value={profileProto}
              onChange={(e) => setProfileProto(e.target.value as WireProtocol)}
            >
              <option value="openai-chat">openai-chat</option>
              <option value="openai-responses">openai-responses</option>
              <option value="anthropic">anthropic</option>
            </select>
            <select
              value={profileDialect}
              onChange={(e) => setProfileDialect(e.target.value as CacheDialect)}
            >
              <option value="generic">generic</option>
              <option value="openai">openai</option>
              <option value="anthropic">anthropic</option>
            </select>
            <button type="button" className="btn-primary" onClick={() => void addProfile()}>
              <Plus size={13} /> Add
            </button>
          </div>
        </div>

        <div style={{ borderTop: "1px solid var(--line)", paddingTop: 10 }}>
          <div style={{ fontSize: 11.5, color: "var(--ink-2)", marginBottom: 6 }}>
            Passive <code>.mcp.json</code> paths (reads server names only — never spawns MCP
            processes):
          </div>
          {config.mcp_config_paths.map((p) => (
            <div key={p} className="setting-row">
              <span className="mono" style={{ fontSize: 11.5 }}>
                {p}
              </span>
              <button type="button" className="btn-ghost" onClick={() => void removeMcpPath(p)}>
                <Trash2 size={13} />
              </button>
            </div>
          ))}
          <div style={{ display: "flex", gap: 6, marginTop: 6 }}>
            <input
              placeholder="/path/to/project/.mcp.json"
              value={mcpPath}
              onChange={(e) => setMcpPath(e.target.value)}
              style={{ flex: 1 }}
            />
            <button type="button" onClick={() => void addMcpPath()}>
              <Plus size={13} /> Import
            </button>
          </div>
        </div>
      </div>

      {/* 自定义模型单价补录 */}
      <div className="panel-card">
        <div className="panel-title">
          <span>CUSTOM MODEL PRICING OVERRIDE (USD / 1M TOKENS)</span>
        </div>
        <div style={{ display: "flex", gap: 6, flexWrap: "wrap", marginBottom: 10 }}>
          <input
            placeholder="model id (e.g. ft:my-model)"
            value={priceModel}
            onChange={(e) => setPriceModel(e.target.value)}
            style={{ flex: 1, minWidth: 180 }}
          />
          <input
            className="mono"
            placeholder="In $/1M"
            value={inputRate}
            onChange={(e) => setInputRate(e.target.value)}
            style={{ width: 88 }}
          />
          <input
            className="mono"
            placeholder="Out $/1M"
            value={outputRate}
            onChange={(e) => setOutputRate(e.target.value)}
            style={{ width: 88 }}
          />
          <input
            className="mono"
            placeholder="Read $/1M"
            value={cacheReadRate}
            onChange={(e) => setCacheReadRate(e.target.value)}
            style={{ width: 88 }}
          />
          <button type="button" className="btn-primary" onClick={() => void submitPrice()}>
            Save Rate
          </button>
        </div>
        <div style={{ maxHeight: 160, overflowY: "auto" }}>
          <table className="audit-table mono">
            <thead>
              <tr>
                <th>Model Pattern</th>
                <th>Input</th>
                <th>Cache Read</th>
                <th>Write 5m</th>
                <th>Output</th>
              </tr>
            </thead>
            <tbody>
              {pricing.slice(0, 15).map((p) => (
                <tr key={p.model_pattern}>
                  <td>{p.model_pattern}</td>
                  <td>${p.input_per_mtok}</td>
                  <td style={{ color: "var(--green)" }}>${p.cache_read_per_mtok}</td>
                  <td>${p.cache_write_5m_per_mtok}</td>
                  <td>${p.output_per_mtok}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      </div>
    </>
  );
}
